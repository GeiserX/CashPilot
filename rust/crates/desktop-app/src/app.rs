//! Core Desktop application context (`DesktopApp`) implementing B19a rows:
//! L01 (`startup`), L02 (`dom_ready`), L03 (`shutdown`), L08 (`get_language_state`),
//! L09 (`set_language`), L10 (`get_settings_state`), L11 (`save_settings`),
//! L12 (`complete_onboarding`), E01 (`get_app_state`), E14 (`notifications`),
//! D12 (`fail_start` / `app:error`), D15 (`logs_dir` / rotation), and K06
//! (`get_credentials` / `save_credentials` / `save_credentials_keeping` / `decrypt_column`).

use crate::SlugLocker;
use crate::activity_notices::{activity_notifications, now_unix};
use crate::credentials::{self, CredentialError};
use crate::engine_state::ThisPc;
use crate::events::{AppEvent, ERR_SETTINGS_LOCKED, ERR_STILL_STARTING, EventSink};
use crate::i18n;
use crate::image_notices::image_update_notifications;
use crate::language::{
    LanguageState, build_language_state, resolve_active_locale, tray_labels_for,
    validate_language_code,
};
use crate::links::{server_link, shown_address};
use crate::logs::{DEFAULT_LOG_CAP_BYTES, RotatingLogWriter, ensure_logs_dir, logs_dir};
use crate::notifications::{Notification, NotificationInputs, build_notifications};
use crate::running::{Due, RunningWork, SHUTDOWN_WAIT};
use crate::secret_copy::{SecretName, fleet_snippets};
use crate::securevm::{InVmFn, LinuxVmRecord};
use crate::settings::{
    CollectorSetting, DesktopConfigView, IpChecksView, SettingsState, apply_settings,
    build_env_settings, effective_ip_checks_mode, env_proxied_only, first_lan_address,
    fleet_url_for, inspect_ip_quality_lists, inspect_network_table, join_host_port, proxied_only,
    supported_currencies, validate_new_server_url,
};
use crate::state::{
    AppState, DeploymentRecord, EarningsRecord, EarningsSummary, PendingDeviceLink, ReminderItem,
    RemindersView, RouteState,
};
use crate::traits::{
    CatalogProvider, ContainerRuntime, DirectStart, EmptyCatalogProvider, Firewall,
    FirewallRuleGuard, JoinRequest, Keychain, KeychainBackendAdapter, LanFence,
    NoopSchedulerProvider, NoopUpstreamProvider, OsKeychainEngine, PairingEnroller, RouteError,
    SchedulerProvider, ServiceRegistrar, UnavailableContainerRuntime, UnavailableFirewall,
    UnavailableLanFence, UnavailablePairingEnroller, UnavailableServiceRegistrar, UpstreamProvider,
};
use crate::window_fit::{DomReadyPlan, fit_window};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use cashpilot_desktop_runtime::client_id::ClientIdentity;
use cashpilot_desktop_runtime::config::{
    CONFIG_LOCK_FILE, ConfigSnapshot, DesktopConfig, PAIRING_FILE, PAIRING_LOCK_FILE, Pairing,
    PairingCredential, PendingCarryOver, carry_over_env_into_config, load_config,
    remove_old_pairing_files,
};
#[cfg(test)]
use cashpilot_desktop_runtime::config::{read_pairing, save_config};
use cashpilot_desktop_runtime::crypto::{EncryptedColumn, MasterKey};
use cashpilot_desktop_runtime::handover::folder::check_data_folder;
use cashpilot_desktop_runtime::handover::helpers::note_on_other_accounts;
use cashpilot_desktop_runtime::handover::old_vm::{self, OsVmHost, VmHost};
use cashpilot_desktop_runtime::handover::start::{DataState, ready_to_open};
use cashpilot_desktop_runtime::handover::texts;
use cashpilot_desktop_runtime::keychain::{
    ACCOUNT_FLEET_KEY, ACCOUNT_PAIRING, ACCOUNT_PAIRING_ALT, FALLBACK_FLEET_KEY, FALLBACK_PAIRING,
    FALLBACK_PAIRING_ALT, KEYRING_SERVICE, KeychainError, MasterKeyError, Secret, VerifyKeyError,
    read_secret, resolve_master_key_verified_with_stats, write_secret,
};
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_runtime::takeover::OsProcessTable;
use cashpilot_store_desktop::Store;
use rusqlite::OptionalExtension;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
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

impl Engines {
    /// The engines of the shipped window. A stand-in here needs its entry in
    /// [`crate::not_ready::NOT_READY`]; a test compares the two.
    pub fn product() -> Self {
        Self {
            runtime: Arc::new(UnavailableContainerRuntime),
            lan_fence: Arc::new(UnavailableLanFence),
            keychain: Arc::new(OsKeychainEngine),
            registrar: Arc::new(UnavailableServiceRegistrar),
            firewall: Arc::new(UnavailableFirewall),
            pairing: Arc::new(UnavailablePairingEnroller),
            catalog: Arc::new(EmptyCatalogProvider),
            scheduler: Arc::new(NoopSchedulerProvider),
            upstream: Arc::new(NoopUpstreamProvider),
        }
    }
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
    /// The services that their provider ended (`dead` in the catalog). Which balance of one
    /// still counts depends on the account, so `get_app_state` leaves it to
    /// `EarningsApp::get_app_state` of `desktop-earnings`.
    pub discontinued: BTreeSet<String>,
    /// Optional per-locale translation overrides; when empty, embedded Desktop
    /// translations from `9aeb83bc` are used automatically.
    pub translations: BTreeMap<String, BTreeMap<String, String>>,
    /// Where to look for the Secure VM of an earlier version.
    pub vm_host: &'static dyn VmHost,
    /// What to log about CashPilot in other accounts of this computer.
    pub other_accounts: fn(&Path) -> Option<String>,
    /// What the start found out before, for the log.
    pub note: Option<String>,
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
            .field("discontinued_len", &self.discontinued.len())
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
            discontinued: BTreeSet::new(),
            translations: BTreeMap::new(),
            vm_host: &OsVmHost,
            other_accounts: |app_dir| {
                note_on_other_accounts(&OsProcessTable::new(), TargetOs::current(), app_dir)
            },
            note: None,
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
    /// Read once at startup from [`StartupOptions::env`].
    env_proxied_only: bool,
    started_fleet_bind: String,
    started_fleet_port: u16,
    master_key: Arc<MasterKey>,
    fleet_key: String,
    os_locales: Vec<String>,
    active_locale: String,
    hostname: String,
    catalog_meta: Vec<CatalogEntryMeta>,
    discontinued: BTreeSet<String>,
    translations: BTreeMap<String, BTreeMap<String, String>>,
    unlinked_devices: BTreeMap<String, Vec<String>>,
    reminders: Vec<ReminderItem>,
    stalls: Vec<Notification>,
    /// Direct containers that a pass could not bring in line with what may run here.
    unsettled: Vec<String>,
    /// See [`DesktopApp::tell`].
    told: Vec<String>,
}

enum Lifecycle {
    Starting,
    Ready(Box<RunningCore>),
    Failed(String),
    Stopped,
}

/// How many entries of [`DesktopApp::tell`] the bell keeps.
const MAX_TOLD: usize = 20;

/// Whether the last check that was made with these saved credentials of a service missed this
/// device: `(slug, device, credentials)`.
type DeviceCheck = Box<dyn Fn(&str, &str, &BTreeMap<String, String>) -> bool + Send + Sync>;

type ShutdownHook = Box<dyn FnOnce() + Send>;
#[cfg(test)]
type TestPause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

/// Shutdown progress. One caller owns the drain; the others wait for its result.
enum ShutdownPhase {
    Running,
    Draining(std::thread::ThreadId),
    Done(Result<(), String>),
}

struct ShutdownState {
    hooks: Vec<ShutdownHook>,
    phase: ShutdownPhase,
}
type PostSaveHook = Arc<dyn Fn(&crate::settings::SaveSettingsOutcome) + Send + Sync>;

/// Shared Desktop application context owned by the GUI and headless daemon.
///
/// `Store` lives behind its own `Mutex<Option<Store>>`, separate from `Mutex<Lifecycle>`,
/// and async engine calls (`runtime`, `lan_fence`, `firewall`) run with neither lock held.
pub struct DesktopApp {
    hidden: Arc<Mutex<Hidden>>,
    engines: Engines,
    /// The one locker of the services: see [`SlugLocker`].
    slugs: SlugLocker,
    events: Arc<dyn EventSink>,
    state: Arc<Mutex<Lifecycle>>,
    store: Mutex<Option<Store>>,
    /// Clone of the live store's purge gate so `with_store_mut` and
    /// `with_store_and_key_mut` take a writer permit BEFORE locking `store`.
    write_gate: Mutex<Option<cashpilot_store_desktop::WriteGate>>,
    shutdown: Mutex<ShutdownState>,
    shutdown_done: Condvar,
    startup_claimed: AtomicBool,
    /// Count of config installs; each install takes the next number under the config lock.
    config_commits: Arc<AtomicU64>,
    /// Number of the newest commit whose post-save effects were delivered.
    effects_delivered: tokio::sync::Mutex<u64>,
    /// Open until shutdown starts. Every config commit holds a read guard from its
    /// admission check through its install; shutdown closes it under the write lock.
    commit_gate: Arc<std::sync::RwLock<bool>>,
    /// A pairing publication that startup completed, whose effects (a Leave's
    /// firewall removal included) are still to be delivered.
    startup_recovery: Mutex<Option<RecoveredPublication>>,
    #[cfg(test)]
    test_pause_before_effects: Mutex<Option<TestPause>>,
    post_save_hooks: Mutex<Vec<PostSaveHook>>,
    device_missing: OnceLock<DeviceCheck>,
    /// Go `App.credentialsMu` with each service's `explicitSaves` (`app.go:91-92`,
    /// `:1821`): how many explicit credential saves each service has had. The earnings
    /// side counts its saves under this lock, and a deploy saves its form under it only
    /// if no explicit save came after the deploy began (`app_credentials.go:153-168`).
    explicit_credential_saves: Mutex<BTreeMap<String, u64>>,
    cancel: CancellationToken,
    running: RunningWork,
    due: Due,
    /// See [`Self::set_native_services`].
    native_services: OnceLock<Vec<String>>,
    /// See [`Self::set_this_pc`].
    this_pc: OnceLock<Arc<dyn ThisPc>>,
    /// See [`Self::note_usage`].
    usage: Mutex<BTreeMap<String, Usage>>,
    /// See [`Self::set_secure_vm_record`].
    secure_vm: Mutex<Option<LinuxVmRecord>>,
    /// See [`Self::set_in_vm`].
    in_vm: std::sync::OnceLock<InVmFn>,
}

/// The CPU in percent and the memory in MB that a service uses now, each as far as it is known.
type Usage = (Option<f64>, Option<f64>);

/// Gives a text without the secrets that it knows.
type TextFilter = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// The filters that are at work, and the number of the next one.
#[derive(Default)]
struct Hidden {
    next: u64,
    filters: BTreeMap<u64, TextFilter>,
}

/// A filter of [`DesktopApp::hide_in_texts`]. It works until this is dropped.
#[must_use]
pub struct HiddenTexts {
    hidden: Arc<Mutex<Hidden>>,
    id: u64,
}

impl Drop for HiddenTexts {
    fn drop(&mut self) {
        lock_hidden(&self.hidden).filters.remove(&self.id);
    }
}

fn lock_hidden(hidden: &Mutex<Hidden>) -> std::sync::MutexGuard<'_, Hidden> {
    hidden
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone)]
struct CommitContext {
    state: Arc<Mutex<Lifecycle>>,
    config_commits: Arc<AtomicU64>,
    commit_gate: Arc<std::sync::RwLock<bool>>,
    cancel: CancellationToken,
}

impl CommitContext {
    fn admit_commit(&self) -> Result<Admitted<'_>, String> {
        let open = self
            .commit_gate
            .read()
            .map_err(|_| "desktop app commit gate poisoned".to_owned())?;
        if !*open || self.cancel.is_cancelled() {
            return Err("app has stopped".to_owned());
        }
        Ok(Admitted {
            _scope: AccountLockCancelScope::set(self.cancel.clone()),
            _gate: open,
        })
    }

    fn install_config_locked(&self, cfg: DesktopConfig) -> Result<u64, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "desktop app state poisoned".to_owned())?;
        let core = require_ready_mut(&mut guard)?;
        core.config = cfg;
        Ok(self.config_commits.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

impl DesktopApp {
    pub fn new(engines: Engines, events: Arc<dyn EventSink>) -> Self {
        Self::with_locker(engines, SlugLocker::unopened(), events)
    }

    /// An app whose engines need the app itself, for its settings and its routes, and its locker.
    /// Until this returns, the reference that `engines` gets leads nowhere.
    pub fn with_engines(
        events: Arc<dyn EventSink>,
        engines: impl FnOnce(&Weak<Self>, &SlugLocker) -> Engines,
    ) -> Arc<Self> {
        Arc::new_cyclic(|app| {
            let slugs = SlugLocker::unopened();
            Self::with_locker(engines(app, &slugs), slugs, events)
        })
    }

    fn with_locker(engines: Engines, slugs: SlugLocker, events: Arc<dyn EventSink>) -> Self {
        Self {
            engines,
            slugs,
            events,
            state: Arc::new(Mutex::new(Lifecycle::Starting)),
            store: Mutex::new(None),
            write_gate: Mutex::new(None),
            shutdown: Mutex::new(ShutdownState {
                hooks: Vec::new(),
                phase: ShutdownPhase::Running,
            }),
            shutdown_done: Condvar::new(),
            startup_claimed: AtomicBool::new(false),
            config_commits: Arc::new(AtomicU64::new(0)),
            effects_delivered: tokio::sync::Mutex::new(0),
            commit_gate: Arc::new(std::sync::RwLock::new(true)),
            startup_recovery: Mutex::new(None),
            #[cfg(test)]
            test_pause_before_effects: Mutex::new(None),
            post_save_hooks: Mutex::new(Vec::new()),
            device_missing: OnceLock::new(),
            explicit_credential_saves: Mutex::new(BTreeMap::new()),
            cancel: CancellationToken::new(),
            running: RunningWork::default(),
            due: Due::default(),
            hidden: Arc::default(),
            native_services: OnceLock::new(),
            this_pc: OnceLock::new(),
            usage: Mutex::default(),
            secure_vm: Mutex::new(LinuxVmRecord::of_this_computer()),
            in_vm: std::sync::OnceLock::new(),
        }
    }

    /// The shared credentials lock and its per-service explicit-save counts (Go
    /// `credentialsMu` and `deployCredentialsLock.explicitSaves`). Hold the guard across
    /// a credential write that must not race an explicit save.
    pub fn lock_explicit_credential_saves(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, BTreeMap<String, u64>>, String> {
        self.explicit_credential_saves
            .lock()
            .map_err(|_| "credentials lock poisoned".to_owned())
    }

    fn commit_context(&self) -> CommitContext {
        CommitContext {
            state: Arc::clone(&self.state),
            config_commits: Arc::clone(&self.config_commits),
            commit_gate: Arc::clone(&self.commit_gate),
            cancel: self.cancel.clone(),
        }
    }

    async fn run_with_pairing_and_config_lock<T: Send + 'static>(
        &self,
        app_dir: &Path,
        f: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let dir = app_dir.to_path_buf();
        let cancel = self.cancel.clone();
        tokio::task::spawn_blocking(move || {
            with_pairing_and_config_lock_cancellable(&dir, Some(&cancel), f)
        })
        .await
        .map_err(|e| format!("settings save task failed: {e}"))?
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

    /// The locker of the services. Everything in this app that changes one takes this one.
    pub fn slug_locker(&self) -> &SlugLocker {
        &self.slugs
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancel.child_token()
    }

    /// The names of the services that this computer can run without Docker. Said once.
    pub fn set_native_services(&self, names: Vec<String>) {
        let _ = self.native_services.set(names);
    }

    /// Who knows this computer, so that the state of Docker can say what is missing. Said once.
    pub fn set_this_pc(&self, pc: Arc<dyn ThisPc>) {
        let _ = self.this_pc.set(pc);
    }

    /// Where root says whether this computer has a Secure VM. Only a test has another place.
    pub fn set_secure_vm_record(&self, record: LinuxVmRecord) {
        *self.secure_vm_record() = Some(record);
    }

    /// Who can say what is in the Secure VM. Said once. Until then nobody can.
    pub fn set_in_vm(&self, ask: InVmFn) {
        let _ = self.in_vm.set(ask);
    }

    fn secure_vm_record(&self) -> MutexGuard<'_, Option<LinuxVmRecord>> {
        self.secure_vm
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What Docker says, and which services run without it. All that shows or uses the state of
    /// Docker takes this one.
    pub async fn runtime_status(&self) -> crate::RuntimeStatus {
        let cancel = self.cancellation_token();
        let mut status = self.engines.runtime.status(cancel).await;
        status.native_services = self.native_services.get().cloned().unwrap_or_default();
        status.native_available = !status.native_services.is_empty();
        let locale = self.active_locale().unwrap_or_else(i18n::current);
        let pc = self.this_pc.get();
        status.judge(&locale, pc.map(|pc| pc.hints()).unwrap_or_default());
        if let Some(pc) = pc {
            status.setup_task = pc.setup_task(&status, &locale);
        }
        status
    }

    /// The steps that a shutdown waits for.
    pub fn running(&self) -> &RunningWork {
        &self.running
    }

    /// What the tasks that change Docker have to do now.
    pub fn due(&self) -> &Due {
        &self.due
    }

    /// Signal cancellation to in-flight startup and background tasks without blocking. No new
    /// step begins.
    pub fn cancel(&self) {
        self.running.close();
        self.cancel.cancel();
    }

    /// From now on no text that any task shows or saves has the secrets that `filter` takes out.
    /// For secrets that are in use and not saved, so that nobody else could know them.
    pub fn hide_in_texts(
        &self,
        filter: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> HiddenTexts {
        let mut hidden = lock_hidden(&self.hidden);
        let id = hidden.next;
        hidden.next += 1;
        hidden.filters.insert(id, Arc::new(filter));
        HiddenTexts {
            hidden: Arc::clone(&self.hidden),
            id,
        }
    }

    /// `text` without the secrets of [`Self::hide_in_texts`].
    pub fn without_hidden(&self, text: &str) -> String {
        let filters: Vec<TextFilter> = lock_hidden(&self.hidden)
            .filters
            .values()
            .cloned()
            .collect();
        filters
            .iter()
            .fold(text.to_owned(), |text, filter| filter(&text))
    }

    /// Whether `why` is only that the app closes. Nothing is wrong then, so it goes to whoever
    /// asked, and into no history and no list of errors.
    pub fn only_closing(&self, why: &str) -> bool {
        self.cancellation_token().is_cancelled()
            && why == crate::i18n::say("go.runtime.lock.closing", &[])
    }

    /// Emit an `app:error` event (D12).
    pub fn emit_error(&self, scope: &str, err: &str) {
        if self.only_closing(err) {
            return;
        }
        self.events.emit(AppEvent::Error {
            scope: scope.to_owned(),
            error: self.without_hidden(err),
        });
    }

    /// Emit an advisory `app:notice` event (D12).
    pub fn emit_notice(&self, scope: &str, message: &str) {
        self.events.emit(AppEvent::Notice {
            scope: scope.to_owned(),
            message: self.without_hidden(message),
        });
    }

    /// Record a fatal startup failure, store `"<scope>: <err>"` so every subsequent
    /// `ready()` call surfaces it immediately, then emit `app:error` (D12).
    ///
    /// The failure is stored before the event is emitted and with no lock held, so a
    /// listener that calls `ready()` sees it. Only a starting (or already failed) app
    /// records a startup failure: `Ready` and the terminal `Stopped` are never replaced,
    /// and no event is emitted for a transition that did not happen.
    pub fn fail_start(&self, scope: &str, err: &str) -> String {
        let formatted = format!("{scope}: {err}");
        let recorded = match self.state.lock() {
            Ok(mut guard) if matches!(*guard, Lifecycle::Starting | Lifecycle::Failed(_)) => {
                *guard = Lifecycle::Failed(formatted.clone());
                true
            }
            _ => false,
        };
        if recorded {
            self.emit_error(scope, err);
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
        // Claim the single startup attempt before any I/O. A second call never opens or
        // writes anything and never replaces the state the first attempt published.
        if self.startup_claimed.swap(true, Ordering::SeqCst) {
            return Err("desktop app startup already ran".to_owned());
        }

        // Before the first write, the log included.
        if let Err(problem) = check_data_folder(&opts.app_dir) {
            return Err(self.fail_start("config", &problem.to_string()));
        }
        self.slugs.open(&opts.app_dir);

        // D15: ensure <appDir>/logs non-fatally (Go never fails startup on logs).
        let logs_path = logs_dir(&opts.app_dir);
        let log_writer = match ensure_logs_dir(&opts.app_dir) {
            Ok(dir) => {
                let w = Arc::new(RotatingLogWriter::new(
                    dir.join("desktop.log"),
                    DEFAULT_LOG_CAP_BYTES,
                ));
                w.log_line("startup: initializing CashPilotClub Desktop");
                for notice in [
                    old_vm::notice(opts.vm_host),
                    (opts.other_accounts)(&opts.app_dir),
                    opts.note.clone(),
                ]
                .into_iter()
                .flatten()
                {
                    w.log_line(&format!("startup: {notice}"));
                }
                Some(w)
            }
            Err(err) => {
                eprintln!("CashPilotClub Desktop: could not create logs folder: {err}");
                None
            }
        };

        // Before anything below writes: data of an earlier version belongs to the takeover,
        // which copies it first. A setting carried over from the environment would change it.
        let opened = ready_to_open(&opts.app_dir, &opts.env).and_then(|(state, settings)| {
            if state == DataState::Fresh {
                // First, so the files written next are not taken for an earlier version's.
                ClientIdentity::load_or_init(&opts.app_dir, None)?;
            }
            Ok(settings)
        });
        let decided = match opened {
            Ok(settings) => settings,
            Err(err) => {
                if let Some(ref w) = log_writer {
                    w.log_line(&format!("startup: {err}"));
                }
                return Err(self.fail_start("config", &err));
            }
        };

        // Complete a pairing publication that a crash left between the config marker
        // and pairing.json, so the Desktop 1.x check below sees the committed pairing. It
        // works only on the settings of the decision above: others were not copied.
        let kc_adapter = KeychainBackendAdapter(self.engines.keychain.as_ref());
        let kc_lock = self.engines.keychain.account_lock_path();
        match with_pairing_and_config_lock(&opts.app_dir, || {
            complete_interrupted_publication_of(
                &decided,
                &opts.app_dir,
                &kc_adapter,
                &kc_lock,
                self.engines.firewall.rule_needed(),
            )
        }) {
            // Its effects are delivered by `deliver_startup_effects` or the next save.
            Ok(recovered) => {
                if let Ok(mut slot) = self.startup_recovery.lock() {
                    *slot = recovered;
                }
            }
            Err(err) => {
                if let Some(ref w) = log_writer {
                    w.log_line(&format!("startup: config error: {err}"));
                }
                return Err(self.fail_start("config", &err));
            }
        }

        // Decide again under the lock of config.json, and save only what this decision saw. An
        // earlier version may have written since the first look, and the marker of an
        // interrupted pairing change hid a Desktop 1.x folder from it. Data that needs a
        // takeover now is refused unchanged: the next start copies it first.
        let loaded = with_config_lock(&opts.app_dir, || {
            let (_, settings) = ready_to_open(&opts.app_dir, &opts.env)?;
            let mut cfg = settings.config.clone();
            let carried = carry_over_env_into_config(&mut cfg, &opts.env);
            if !settings.existed() || !carried.is_empty() {
                settings
                    .replace_with(&opts.app_dir, &cfg)
                    .map_err(|e| texts::open_again(&e))?;
            }
            Ok(cfg)
        });
        let cfg = match loaded {
            Ok(cfg) => cfg,
            Err(err) => {
                if let Some(ref w) = log_writer {
                    w.log_line(&format!("startup: config error: {err}"));
                }
                return Err(self.fail_start("config", &err));
            }
        };

        // Open the store. An old database that appears only now stays as it is.
        let data_dir = opts.app_dir.join("data");
        let store = match Store::open_current_accounts(&data_dir) {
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
        // The key is accepted when any stored value decrypts; the full scan also counts
        // the values it cannot read, and startup reports that partial result.
        let (resolved_key, key_stats) = match resolve_startup_master_key(
            &kc_adapter,
            &kc_lock,
            &opts.app_dir,
            Some(store.connection()),
            opts.allow_mint_master_key,
        ) {
            Ok(res) => res,
            Err(err) => {
                let err = match err {
                    VerifyKeyError::ScanFailed(reason) => {
                        MasterKeyError::RefusedNoMint { reason }.to_string()
                    }
                    VerifyKeyError::Key(e) => e.to_string(),
                };
                if let Some(ref w) = log_writer {
                    w.log_line(&format!("startup: master key error: {err}"));
                }
                let _ = store.close();
                return Err(self.fail_start("store", &err));
            }
        };
        let unreadable_notice = (key_stats.undecryptable > 0).then(|| {
            format!(
                "{} of {} stored encrypted values cannot be read with the active master key; \
                 they are kept unchanged and saving over them is refused",
                key_stats.undecryptable,
                key_stats.total()
            )
        });
        if let (Some(msg), Some(w)) = (&unreadable_notice, &log_writer) {
            w.log_line(&format!("startup: master key: {msg}"));
        }

        // Fleet API key is non-fatal (matches Go app.go:361-366).
        let fleet_key = match ensure_fleet_api_key(&kc_adapter, &kc_lock, &opts.app_dir) {
            Ok(key) => key,
            Err(err) => {
                self.emit_error("fleet-api", &err);
                String::new()
            }
        };

        let (system_locale, active_locale) =
            resolve_active_locale(&cfg.language, &opts.os_locales, &[]);
        // Go applyLanguage (i18n_app.go:64): backend text follows the active language.
        crate::i18n::set_current(&active_locale);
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
        // Nothing is set up, updated or linked for a service that ended.
        catalog_meta.retain(|m| !opts.discontinued.contains(&m.slug));
        let started_fleet_bind = cfg.fleet_bind_address.clone();
        let started_fleet_port = cfg.fleet_port;
        let core = RunningCore {
            app_dir: opts.app_dir,
            logs_dir: logs_path,
            log_writer: log_writer.clone(),
            config: cfg,
            env_proxied_only: env_proxied_only(&opts.env),
            started_fleet_bind,
            started_fleet_port,
            master_key: Arc::new(resolved_key.key),
            fleet_key,
            os_locales: opts.os_locales,
            active_locale,
            hostname: opts.hostname,
            catalog_meta,
            discontinued: opts.discontinued,
            translations: opts.translations,
            unlinked_devices: BTreeMap::new(),
            reminders: Vec::new(),
            stalls: Vec::new(),
            unsettled: Vec::new(),
            told: Vec::new(),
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
        let gate = store.write_gate();
        let mut store_guard = self.lock_store()?;
        *store_guard = Some(store);
        if let Ok(mut slot) = self.write_gate.lock() {
            *slot = Some(gate);
        }
        *state_guard = Lifecycle::Ready(Box::new(core));
        drop(store_guard);
        drop(state_guard);
        if let Some(msg) = unreadable_notice {
            self.emit_notice("store", &msg);
        }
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
    /// Once shutdown has started, the hook runs at once on the calling thread instead,
    /// so a late registration is never dropped.
    pub fn register_shutdown_hook(&self, hook: impl FnOnce() + Send + 'static) {
        let late = match self.shutdown.lock() {
            Ok(mut st) if matches!(st.phase, ShutdownPhase::Running) => {
                st.hooks.push(Box::new(hook));
                return;
            }
            _ => Box::new(hook) as ShutdownHook,
        };
        late();
    }

    /// L03: Cancel in-flight work, wait for the steps that run ([`SHUTDOWN_WAIT`] at most), mark
    /// `Stopped` (terminal), drain registered hooks, flush logs, and close the store.
    ///
    /// The first caller owns the drain. Concurrent callers wait until it finishes and
    /// return its result; later calls return that result at once. A hook that calls
    /// `shutdown()` from the draining thread returns `Ok` instead of waiting for itself.
    pub fn shutdown(&self) -> Result<(), String> {
        self.cancel();
        {
            let mut st = self
                .shutdown
                .lock()
                .map_err(|_| "desktop app shutdown lock poisoned".to_owned())?;
            loop {
                match &st.phase {
                    ShutdownPhase::Running => {
                        st.phase = ShutdownPhase::Draining(std::thread::current().id());
                        break;
                    }
                    ShutdownPhase::Draining(owner) if *owner == std::thread::current().id() => {
                        return Ok(());
                    }
                    ShutdownPhase::Draining(_) => {
                        st = self
                            .shutdown_done
                            .wait(st)
                            .map_err(|_| "desktop app shutdown lock poisoned".to_owned())?;
                    }
                    ShutdownPhase::Done(res) => return res.clone(),
                }
            }
        }
        // The result is published even if the drain panics, so waiters never hang.
        let res =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.drain_for_shutdown()))
                .unwrap_or_else(|_| Err("desktop app shutdown panicked".to_owned()));
        if let Ok(mut st) = self.shutdown.lock() {
            st.phase = ShutdownPhase::Done(res.clone());
        }
        self.shutdown_done.notify_all();
        res
    }

    fn drain_for_shutdown(&self) -> Result<(), String> {
        // Before anything closes: what ends now still records its result.
        let still = self.running.wait(SHUTDOWN_WAIT);
        // Close the commit gate first. This waits for a commit already admitted to
        // install its config, and refuses every later commit before it writes.
        match self.commit_gate.write() {
            Ok(mut open) => *open = false,
            Err(poisoned) => *poisoned.into_inner() = false,
        }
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
        if let Ok(mut slot) = self.write_gate.lock() {
            *slot = None;
        }

        let hooks: Vec<ShutdownHook> = {
            let mut st = self
                .shutdown
                .lock()
                .map_err(|_| "desktop app shutdown lock poisoned".to_owned())?;
            std::mem::take(&mut st.hooks)
        };
        // A panicking hook must not skip the remaining cleanup.
        let mut hook_err = None;
        for hook in hooks {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(hook)).is_err() {
                hook_err.get_or_insert_with(|| "a shutdown hook panicked".to_owned());
            }
        }

        if let Lifecycle::Ready(core) = prev
            && let Some(ref w) = core.log_writer
        {
            if still > 0 {
                w.log_line(&format!("shutdown: {still} step(s) did not end in time"));
            }
            w.log_line("shutdown: closing desktop store");
            let _ = w.close();
        }
        if let Some(store) = taken_store {
            store
                .close()
                .map_err(|e| format!("failed to close desktop store: {e}"))?;
        }
        hook_err.map_or(Ok(()), Err)
    }

    /// Admit one config commit. The guard is held through the write and the install, so
    /// shutdown waits for an admitted commit, and a commit that comes after shutdown
    /// started is refused before it writes anything.
    /// Admit one commit. While the returned guard lives on this thread, an account-lock
    /// wait stops when the app is cancelled, so a lock held by another data folder
    /// never keeps Quit waiting on this commit.
    fn admit_commit(&self) -> Result<Admitted<'_>, String> {
        let open = self
            .commit_gate
            .read()
            .map_err(|_| "desktop app commit gate poisoned".to_owned())?;
        if !*open || self.cancel.is_cancelled() {
            return Err("app has stopped".to_owned());
        }
        Ok(Admitted {
            _scope: AccountLockCancelScope::set(self.cancel.clone()),
            _gate: open,
        })
    }

    /// Say what startup found about an old pairing key. No later start finds it again. The other
    /// effects stay for [`Self::deliver_startup_effects`].
    pub fn say_startup_notice(&self) {
        let recovered = self.startup_recovery.lock().ok();
        let notice = recovered.and_then(|mut found| found.as_mut()?.legacy_notice.take());
        if let Some(notice) = notice {
            self.emit_notice("pairing", &notice);
        }
    }

    /// Deliver the effects of a pairing publication that startup completed (a Leave's
    /// firewall removal included). The GUI calls this once startup is ready; the next
    /// save also delivers it, whichever runs first.
    pub async fn deliver_startup_effects(&self) {
        let Some(rec) = self.startup_recovery.lock().ok().and_then(|mut g| g.take()) else {
            return;
        };
        let (locale, app_dir, collect_interval) = match self.lock_state() {
            Ok(guard) => match require_ready(&guard) {
                Ok(core) => (
                    core.active_locale.clone(),
                    core.app_dir.clone(),
                    core.config.collect_interval_minutes,
                ),
                Err(_) => return,
            },
            Err(_) => return,
        };
        let outcome = crate::settings::SaveSettingsOutcome {
            pairing_left: rec.left,
            ..Default::default()
        };
        if let Some(ref notice) = rec.legacy_notice {
            self.emit_notice("pairing", notice);
        }
        if rec.firewall_only {
            if rec.retire_firewall {
                self.deliver_firewall_retirement(&app_dir, &rec.revision)
                    .await;
            }
            return;
        }
        if rec.retire_firewall && !rec.left {
            self.deliver_firewall_retirement(&app_dir, &rec.revision)
                .await;
        }
        // Commit 0 is the config startup installed; any later save supersedes it.
        self.run_post_save_effects(
            0,
            &locale,
            &app_dir,
            &outcome,
            collect_interval,
            Some(&rec.revision),
        )
        .await;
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
        crate::i18n::set_current(&active);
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
        self.set_language_report_published(code, webview)
            .map_err(|(_, err)| err)
    }

    /// Like [`Self::set_language`], but on error returns `(published, err)` where
    /// `published == true` means the new locale was already written to `config.json` and
    /// installed as the active locale before a post-rename durability step failed, so the
    /// shell can still relabel the tray before propagating the durability error.
    pub fn set_language_report_published(
        &self,
        code: &str,
        webview: &[String],
    ) -> Result<LanguageState, (bool, String)> {
        let (app_dir, active_locale) = {
            let guard = self.lock_state().map_err(|e| (false, e))?;
            let core = require_ready(&guard).map_err(|e| (false, e))?;
            (core.app_dir.clone(), core.active_locale.clone())
        };
        validate_language_code(&active_locale, code).map_err(|e| (false, e))?;
        // Install the new config while the config lock is still held, so two saves
        // reach memory in the same order they reached disk.
        let mut published = false;
        let res = with_config_lock(&app_dir, || {
            let _admitted = self.admit_commit()?;
            let (mut cfg, _) = load_config(&app_dir)?;
            cfg.language = code.to_owned();
            let write_res = write_config_atomic_report_published(&app_dir, &cfg);
            if let Err((false, err)) = write_res {
                return Err(err);
            }
            published = true;
            #[cfg(test)]
            tests::run_after_config_commit_hook();
            let mut guard = self.lock_state()?;
            let core = require_ready_mut(&mut guard)?;
            core.config = cfg;
            self.config_commits.fetch_add(1, Ordering::SeqCst);
            let (system, active) =
                resolve_active_locale(&core.config.language, &core.os_locales, webview);
            core.active_locale = active.clone();
            crate::i18n::set_current(&active);
            if let Err((true, err)) = write_res {
                return Err(err);
            }
            let override_msgs = core.translations.get(&active).cloned();
            Ok(build_language_state(
                &core.config.language,
                &system,
                &active,
                override_msgs,
            ))
        });
        res.map_err(|err| (published, err))
    }

    /// Install `cfg` as the live config. Callers hold the config lock, so installs
    /// happen in the order their writes reached disk. Returns the commit number used
    /// to order post-save effects.
    fn install_config_locked(&self, cfg: DesktopConfig) -> Result<u64, String> {
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        core.config = cfg;
        Ok(self.config_commits.fetch_add(1, Ordering::SeqCst) + 1)
    }

    /// The address other computers use to report here.
    fn fleet_ui_url(&self, cfg: &DesktopConfig) -> String {
        let listen = self
            .engines
            .upstream
            .fleet_listen_addr()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| join_host_port(&cfg.fleet_bind_address, cfg.fleet_port));
        fleet_url_for(&listen, first_lan_address)
    }

    /// What a copy of `name` puts in the clipboard; `None` when no key could be read or
    /// made. Only [`crate::secret_copy::SecretCopier`] calls it, and no answer to the
    /// window holds it.
    pub(crate) fn secret_to_copy(&self, name: SecretName) -> Result<Option<String>, String> {
        let (cfg, key) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (core.config.clone(), core.fleet_key.clone())
        };
        if key.is_empty() {
            return Ok(None);
        }
        let snippets = || fleet_snippets(&self.fleet_ui_url(&cfg), &key, &cfg.hostname_prefix);
        Ok(Some(match name {
            SecretName::FleetKey => key,
            SecretName::FleetWorkerSnippet => snippets().0,
            SecretName::FleetMobileSnippet => snippets().1,
        }))
    }

    /// The key of the devices that report here, for the server that checks it. No answer to the
    /// window may hold it. Empty when none could be read or made.
    pub fn fleet_key(&self) -> Result<cashpilot_desktop_runtime::keychain::Secret, String> {
        let guard = self.lock_state()?;
        Ok(cashpilot_desktop_runtime::keychain::Secret::new(
            require_ready(&guard)?.fleet_key.clone(),
        ))
    }

    /// The saved server address, read at the click, as `open_my_server` opens it.
    pub fn my_server_link(&self) -> Result<String, String> {
        let guard = self.lock_state()?;
        let core = require_ready(&guard)?;
        server_link(&core.active_locale, &core.config.upstream_url)
    }

    /// L10: Return the current Settings state (localized Go labels, dead settings dropped,
    /// `upstreamKey` + 6 §3.7 rows + `ipChecks.lists`, and K06 collector checks).
    pub fn get_settings_state(&self) -> Result<SettingsState, String> {
        let (app_dir, env_proxied_only) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (core.app_dir.clone(), core.env_proxied_only)
        };
        let kc_adapter = KeychainBackendAdapter(self.engines.keychain.as_ref());
        // Copy the live config and read the pairing credential under the config lock.
        // Every publisher holds that lock from the pairing write through the config
        // install, so both come from the same pairing revision.
        let (cfg, fleet_key_saved, locale, catalog_meta, master_key, upstream_key_saved) =
            with_config_lock(&app_dir, || {
                let (cfg, fleet_key_saved, locale, catalog_meta, master_key) = {
                    let guard = self.lock_state()?;
                    let core = require_ready(&guard)?;
                    (
                        core.config.clone(),
                        // Startup makes a key when there is none, so an empty one means that
                        // the keychain could not be used.
                        (!core.fleet_key.is_empty()).then_some(true),
                        core.active_locale.clone(),
                        core.catalog_meta.clone(),
                        Arc::clone(&core.master_key),
                    )
                };
                let upstream_key_saved = pairing_key_saved(&app_dir, &kc_adapter, &cfg);
                Ok((
                    cfg,
                    fleet_key_saved,
                    locale,
                    catalog_meta,
                    master_key,
                    upstream_key_saved,
                ))
            })?;

        let fleet_ui_url = self.fleet_ui_url(&cfg);
        let environment = build_env_settings(
            &locale,
            &cfg,
            env_proxied_only,
            &app_dir,
            fleet_key_saved,
            &fleet_ui_url,
            upstream_key_saved,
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
            networks: Some(inspect_network_table(&app_dir.join("data"))),
        };

        Ok(SettingsState {
            environment,
            collectors,
            config: DesktopConfigView::from(&cfg),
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
        let (locale, app_dir, snapshot_cfg, env_proxied_only) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (
                core.active_locale.clone(),
                core.app_dir.clone(),
                core.config.clone(),
                core.env_proxied_only,
            )
        };

        // Pre-validate non-pairing settings before touching pairing or disk.
        let mut preview_cfg = snapshot_cfg.clone();
        let files = self.engines.runtime.start_programs().any();
        let _ = apply_settings(&locale, &mut preview_cfg, env_proxied_only, files, values)?;

        let has_addr = values.contains_key("upstreamUrl");
        let has_key = values.contains_key("upstreamKey");
        let kc_lock = self.engines.keychain.account_lock_path();
        let firewall_needed = self.engines.firewall.rule_needed();

        // Finish a pairing publication that an earlier save or a crash left between the
        // config marker and pairing.json, and deliver its effects (a Leave included),
        // before this save plans against the disk state.
        self.deliver_startup_effects().await;
        let recovered = {
            let commit_ctx = self.commit_context();
            let dir = app_dir.clone();
            let keychain = Arc::clone(&self.engines.keychain);
            let kc_lock = kc_lock.clone();
            self.run_with_pairing_and_config_lock(&app_dir, move || {
                let _admitted = commit_ctx.admit_commit()?;
                let kc_adapter = KeychainBackendAdapter(keychain.as_ref());
                match complete_interrupted_publication_locked(
                    &dir,
                    &kc_adapter,
                    &kc_lock,
                    firewall_needed,
                )? {
                    Some(rec) if rec.firewall_only => Ok(Some((rec, 0, 0))),
                    Some(rec) => {
                        let (cfg, _) = load_config(&dir)?;
                        let collect_interval = cfg.collect_interval_minutes;
                        let seq = commit_ctx.install_config_locked(cfg)?;
                        Ok(Some((rec, collect_interval, seq)))
                    }
                    None => Ok(None),
                }
            })
            .await?
        };
        if let Some((rec, collect_interval, seq)) = recovered {
            if let Some(ref notice) = rec.legacy_notice {
                self.emit_notice("pairing", notice);
            }
            if rec.firewall_only {
                if rec.retire_firewall {
                    self.deliver_firewall_retirement(&app_dir, &rec.revision)
                        .await;
                }
            } else {
                if rec.retire_firewall && !rec.left {
                    self.deliver_firewall_retirement(&app_dir, &rec.revision)
                        .await;
                }
                let outcome = crate::settings::SaveSettingsOutcome {
                    pairing_left: rec.left,
                    ..Default::default()
                };
                self.run_post_save_effects(
                    seq,
                    &locale,
                    &app_dir,
                    &outcome,
                    collect_interval,
                    Some(&rec.revision),
                )
                .await;
            }
        }

        // Evaluate Go's saveSettingsPairing branches in order. The plan reads config.json,
        // pairing.json and the credential under the config lock, so all three come from
        // one pairing generation.
        let addr = values
            .get("upstreamUrl")
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .unwrap_or_default();
        let key = values
            .get("upstreamKey")
            .map(|s| s.trim().to_owned())
            .unwrap_or_default();
        let pairing_plan = {
            let dir = app_dir.clone();
            let locale = locale.clone();
            let keychain = Arc::clone(&self.engines.keychain);
            let addr = addr.clone();
            let key = key.clone();
            self.run_with_pairing_and_config_lock(&app_dir, move || {
                if !(has_addr || has_key) {
                    return Ok(PairingPlan::NoOp);
                }
                let kc_adapter = KeychainBackendAdapter(keychain.as_ref());
                let (disk_cfg, _) = load_config(&dir)?;
                plan_settings_pairing(
                    &locale,
                    &dir,
                    &kc_adapter,
                    &disk_cfg,
                    &addr,
                    has_addr,
                    &key,
                    has_key,
                )
            })
            .await?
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
            // The enroller owns pairing publication. Success counts only when it committed
            // a new revision for the requested server; then apply the non-pairing settings.
            let (outcome, collect_interval, seq, incomplete) = {
                let commit_ctx = self.commit_context();
                let dir = app_dir.clone();
                let locale = locale.clone();
                let keychain = Arc::clone(&self.engines.keychain);
                let values = values.clone();
                let revision = res.revision.clone();
                self.run_with_pairing_and_config_lock(&app_dir, move || {
                    let _admitted = commit_ctx.admit_commit()?;
                    let kc_adapter = KeychainBackendAdapter(keychain.as_ref());
                    verify_enrolled_pairing_locked(
                        &dir,
                        &kc_adapter,
                        &req,
                        current.as_ref(),
                        &revision,
                    )?;
                    // The enroller's pairing is committed from here on. If the other settings
                    // fail to save, the committed config is still installed and its effects
                    // delivered, as on the direct publication path; the caller gets the error.
                    let (committed_cfg, _) = load_config(&dir)?;
                    let mut disk_cfg = committed_cfg.clone();
                    match apply_settings(&locale, &mut disk_cfg, env_proxied_only, files, &values)
                    {
                        Ok(outcome) => {
                            // The join is complete, so nothing can take it back.
                            disk_cfg.set_hub_note(None);
                            match write_config_atomic_report_published(&dir, &disk_cfg) {
                                Ok(()) => {
                                    let collect_interval = disk_cfg.collect_interval_minutes;
                                    let seq = commit_ctx.install_config_locked(disk_cfg)?;
                                    Ok((outcome, collect_interval, seq, None))
                                }
                                Err((true, err)) => {
                                    // config.json was already published before a post-rename durability
                                    // error; reconcile live state to disk_cfg and report the error.
                                    let collect_interval = disk_cfg.collect_interval_minutes;
                                    let seq = commit_ctx.install_config_locked(disk_cfg)?;
                                    Ok((outcome, collect_interval, seq, Some(err)))
                                }
                                Err((false, err)) => {
                                    let collect_interval = committed_cfg.collect_interval_minutes;
                                    let seq = commit_ctx.install_config_locked(committed_cfg)?;
                                    Ok((
                                        crate::settings::SaveSettingsOutcome::default(),
                                        collect_interval,
                                        seq,
                                        Some(format!(
                                            "the pairing change was saved, but the other settings were not: {err}"
                                        )),
                                    ))
                                }
                            }
                        }
                        Err(err) => {
                            let collect_interval = committed_cfg.collect_interval_minutes;
                            let seq = commit_ctx.install_config_locked(committed_cfg)?;
                            Ok((
                                crate::settings::SaveSettingsOutcome::default(),
                                collect_interval,
                                seq,
                                Some(format!(
                                    "the pairing change was saved, but the other settings were not: {err}"
                                )),
                            ))
                        }
                    }
                })
                .await?
            };
            self.run_post_save_effects(seq, &locale, &app_dir, &outcome, collect_interval, None)
                .await;
            if let Some(err) = incomplete {
                return Err(err);
            }
            return self.get_settings_state();
        }

        // Step 2: atomically reload config, verify pairing revision, write pairing.json
        // (via temp+rename) and config.json under pairing.json.lock -> config.json.lock,
        // rolling back pairing.json on failure. The result is installed before the locks release.
        let (saved, seq) = {
            let commit_ctx = self.commit_context();
            let dir = app_dir.clone();
            let locale = locale.clone();
            let keychain = Arc::clone(&self.engines.keychain);
            let kc_lock = kc_lock.clone();
            let values = values.clone();
            self.run_with_pairing_and_config_lock(&app_dir, move || {
                let _admitted = commit_ctx.admit_commit()?;
                let kc_adapter = KeychainBackendAdapter(keychain.as_ref());
                // Plan again under this lock: another save may have published since the plan
                // above, and a publication must name the generation it was planned from.
                let pairing_plan = if !(has_addr || has_key) {
                    PairingPlan::NoOp
                } else {
                    let (disk_cfg, _) = load_config(&dir)?;
                    plan_settings_pairing(
                        &locale,
                        &dir,
                        &kc_adapter,
                        &disk_cfg,
                        &addr,
                        has_addr,
                        &key,
                        has_key,
                    )?
                };
                if matches!(pairing_plan, PairingPlan::Enrol { .. }) {
                    return Err("the pairing changed while saving; save again".to_owned());
                }
                let saved = save_settings_locked_with(
                    &dir,
                    &locale,
                    &kc_adapter,
                    &kc_lock,
                    firewall_needed,
                    env_proxied_only,
                    files,
                    &values,
                    &pairing_plan,
                    write_file_atomic,
                    write_config_atomic_report_published,
                )?;
                let seq = commit_ctx.install_config_locked(saved.cfg.clone())?;
                Ok((saved, seq))
            })
            .await?
        };

        #[cfg(test)]
        self.pause_before_effects_for_test().await;

        // A committed pairing change delivers its effects even when the remaining
        // settings failed to save; the caller then gets that error.
        self.run_post_save_effects(
            seq,
            &locale,
            &app_dir,
            &saved.outcome,
            saved.cfg.collect_interval_minutes,
            saved.published_rev.as_deref(),
        )
        .await;
        if let Some(ref notice) = saved.legacy_notice {
            self.emit_notice("pairing", notice);
        }
        if let Some(err) = saved.incomplete {
            return Err(err);
        }
        self.get_settings_state()
    }

    #[cfg(test)]
    async fn pause_before_effects_for_test(&self) {
        let pause = self
            .test_pause_before_effects
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some((paused, release)) = pause {
            let _ = paused.send(());
            let _ = release.await;
        }
    }

    fn live_fleet_differs_from_startup(&self) -> bool {
        self.state.lock().ok().is_some_and(|guard| match &*guard {
            Lifecycle::Ready(core) => {
                core.config.fleet_port != core.started_fleet_port
                    || core.config.fleet_bind_address != core.started_fleet_bind
            }
            _ => false,
        })
    }

    async fn deliver_firewall_retirement(&self, app_dir: &Path, pairing_rev: &str) {
        if !self.engines.firewall.rule_needed() {
            return;
        }
        let cancel = self.cancellation_token();
        let guard = (!pairing_rev.is_empty()).then(|| FirewallRuleGuard {
            pairing_path: app_dir.join(PAIRING_FILE),
            pairing_revision: pairing_rev.to_owned(),
        });
        match self
            .engines
            .firewall
            .remove_rule(SERVER_COMMANDS_FIREWALL_RULE_ID, guard.as_ref(), cancel)
            .await
        {
            Ok(()) => {
                if !pairing_rev.is_empty() {
                    let dir = app_dir.to_path_buf();
                    let rev = pairing_rev.to_owned();
                    let lock_cancel = self.cancellation_token();
                    let _ = tokio::task::spawn_blocking(move || {
                        with_config_lock_cancellable(&dir, Some(&lock_cancel), || {
                            clear_firewall_retire_marker_if_matching(&dir, &rev);
                            Ok(())
                        })
                    })
                    .await;
                }
            }
            Err(err) => {
                self.emit_notice("server-commands", &err.to_string());
            }
        }
    }

    /// Deliver the effects of config commit `seq`. Effects run one commit at a time,
    /// and a commit older than one already delivered is skipped, so an earlier Leave
    /// never reaches upstream or the hooks after a newer save.
    async fn run_post_save_effects(
        &self,
        seq: u64,
        locale: &str,
        app_dir: &Path,
        outcome: &crate::settings::SaveSettingsOutcome,
        collect_interval_minutes: i32,
        new_pairing_rev: Option<&str>,
    ) {
        let mut delivered = self.effects_delivered.lock().await;
        // A committed Leave's firewall retirement is not a notification a newer save
        // can replace: that save may not touch pairing at all. It always runs, and the
        // guard names the Leave's revision, so the provider removes nothing once a
        // newer pairing revision (a re-join) is on disk.
        if outcome.pairing_left && self.engines.firewall.rule_needed() {
            self.deliver_firewall_retirement(app_dir, new_pairing_rev.unwrap_or(""))
                .await;
        }
        // The newer save may not touch these two either. Who does them reads the newest setting.
        if outcome.proxied_only_changed {
            self.due.hold.notify_one();
        }
        if outcome.isolation_changed {
            self.due.fence.notify_one();
        }
        if outcome.ip_checks_changed {
            self.due.ip_checks.notify_one();
        }
        if seq < *delivered {
            // A newer commit superseded this one's pairing effects and hooks, but not a
            // fleet port/bind change that still differs from the running process.
            if outcome.fleet_restart_needed && self.live_fleet_differs_from_startup() {
                self.emit_notice(
                    "fleet-api",
                    &i18n::t(locale, "go.app.notice.fleetRestart", &[]),
                );
            }
            return;
        }
        *delivered = seq;

        if outcome.fleet_restart_needed {
            self.emit_notice(
                "fleet-api",
                &i18n::t(locale, "go.app.notice.fleetRestart", &[]),
            );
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
        with_config_lock(&app_dir, || {
            let _admitted = self.admit_commit()?;
            let (mut cfg, _) = load_config(&app_dir)?;
            cfg.first_run_complete = true;
            if cfg.mode.trim().is_empty() {
                cfg.mode = if cfg.upstream_url.trim().is_empty() {
                    "lead".to_owned()
                } else {
                    "follower".to_owned()
                };
            }
            match write_config_atomic_report_published(&app_dir, &cfg) {
                Ok(()) => self.install_config_locked(cfg).map(|_| ()),
                Err((true, err)) => {
                    let _ = self.install_config_locked(cfg);
                    Err(err)
                }
                Err((false, err)) => Err(err),
            }
        })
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
        let _permit = self
            .acquire_write_permit()
            .map_err(CredentialError::Sqlite)?;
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
        let _permit = self
            .acquire_write_permit()
            .map_err(CredentialError::Sqlite)?;
        let mut store_guard = self.lock_store().map_err(CredentialError::Sqlite)?;
        let store = store_guard
            .as_mut()
            .ok_or_else(|| CredentialError::Sqlite("desktop store is closed".to_owned()))?;
        credentials::delete_credentials_with_key(store, &key, slug)
    }

    /// Read the last completed check from the same registry as the device-link retries.
    pub fn register_device_check(
        &self,
        missing: impl Fn(&str, &str, &BTreeMap<String, String>) -> bool + Send + Sync + 'static,
    ) {
        let _ = self.device_missing.set(Box::new(missing));
    }

    /// The device of each service here, and those that the provider misses. A reply for an old
    /// device or an old account must not offer its claim link after a change.
    fn checked_devices(
        &self,
        logins: BTreeMap<String, (String, BTreeMap<String, String>)>,
        fallback: BTreeMap<String, Vec<String>>,
    ) -> (BTreeMap<String, String>, BTreeMap<String, Vec<String>>) {
        let unlinked = self.device_missing.get().map_or(fallback, |missing| {
            logins
                .iter()
                .filter(|(slug, (id, login))| missing(slug, id, login))
                .map(|(slug, (id, _))| (slug.clone(), vec![id.clone()]))
                .collect()
        });
        let running = logins.into_iter().map(|(slug, (id, _))| (slug, id));
        (running.collect(), unlinked)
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

    /// Whether the provider ended the service (`StartupOptions::discontinued`).
    pub fn discontinued(&self, slug: &str) -> bool {
        self.lock_state().is_ok_and(|guard| {
            require_ready(&guard).is_ok_and(|core| core.discontinued.contains(slug))
        })
    }

    /// Set the traffic stall entries for the notification bell (Go `stallNotifications`).
    /// Dynamic stall entries retain their parameters and are localized again when
    /// the bell is read.
    pub fn set_stall_notifications(&self, stalls: Vec<Notification>) -> Result<(), String> {
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        core.stalls = stalls;
        Ok(())
    }

    /// The alerts that other parts of the app give, in the order of the bell (Go
    /// `App.notifications`): Activity, a copy without traffic, then `images`. A new source gets its
    /// line here, so that the bell and the state both have it.
    fn other_alerts(
        &self,
        locale: &str,
        images: Vec<Notification>,
    ) -> Result<Vec<Notification>, String> {
        let mut alerts =
            self.with_store(|store| activity_notifications(store, locale, now_unix()))?;
        let guard = self.lock_state()?;
        alerts.extend(require_ready(&guard)?.stalls.iter().cloned());
        alerts.extend(images);
        Ok(alerts)
    }

    /// Name the direct containers that are not in line yet with what may run from this
    /// computer's own IP. The bell shows them until this is called without any.
    pub fn set_unsettled(&self, unsettled: Vec<String>) -> Result<(), String> {
        let mut guard = self.lock_state()?;
        require_ready_mut(&mut guard)?.unsettled = unsettled;
        Ok(())
    }

    /// Tell the user what the app did in Docker by itself, or could not do. A message on the
    /// screen goes away, and at the start nobody may look yet, so the bell keeps it, once, until
    /// the app ends. `false`: the app has no bell now, because it starts or ends, so nobody was
    /// told.
    pub fn tell(&self, text: &str) -> bool {
        let text = &self.without_hidden(text);
        let new = self.lock_state().and_then(|mut guard| {
            let core = require_ready_mut(&mut guard)?;
            let new = !core.told.contains(text);
            if new {
                core.told.truncate(MAX_TOLD - 1);
                core.told.insert(0, text.to_owned());
            }
            Ok(new)
        });
        if new == Ok(true) {
            self.emit_error("containers", text);
            self.events.emit(AppEvent::Changed);
        }
        new.is_ok()
    }

    /// What the first copy of `slug` uses now. `None`: not known. Both `None` forget it, which each
    /// change of the service does, so that no figure is shown for a copy that it is not of.
    pub fn note_usage(&self, slug: &str, cpu_percent: Option<f64>, memory_mb: Option<f64>) {
        let mut usage = self
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cpu_percent.is_none() && memory_mb.is_none() {
            usage.remove(slug);
        } else {
            usage.insert(slug.to_owned(), (cpu_percent, memory_mb));
        }
    }

    /// Put into each row what [`Self::note_usage`] was told. A service that does not run uses
    /// nothing that anybody measured, so its row has none.
    pub fn fill_usage(&self, rows: &mut [DeploymentRecord]) {
        let usage = self
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for row in rows {
            let known = usage.get(&row.slug).filter(|_| row.status == "running");
            (row.cpu_percent, row.memory_mb) = known.copied().unwrap_or_default();
        }
    }

    /// Have the screens read the app state again.
    pub fn emit_changed(&self) {
        self.events.emit(AppEvent::Changed);
    }

    /// The config this app holds in memory, read without the config lock, as Go
    /// reads `a.cfg.Config()` (`mode.go:45-47`, `reminders_app.go:42-45`).
    pub fn live_config(&self) -> Result<DesktopConfig, String> {
        let guard = self.lock_state()?;
        Ok(require_ready(&guard)?.config.clone())
    }

    /// Go `refreshConfig`: read the saved config again, so a join or a switch that
    /// another process saved holds here too.
    pub fn reload_config(&self) -> Result<(), String> {
        let app_dir = {
            let guard = self.lock_state()?;
            require_ready(&guard)?.app_dir.clone()
        };
        with_config_lock(&app_dir, || self.install_saved_config(&app_dir))
    }

    /// [`Self::reload_config`] for async callers: the config-lock wait runs on a
    /// blocking task and ends when the app stops, or after [`SETTINGS_WAIT`] with
    /// [`ERR_SETTINGS_LOCKED`]. Then nothing was read, and no caller may go on as if it was.
    pub async fn reload_config_off_worker(&self) -> Result<(), String> {
        let app_dir = {
            let guard = self.lock_state()?;
            require_ready(&guard)?.app_dir.clone()
        };
        let cancel = self.cancellation_token();
        let lock_path = app_dir.join(CONFIG_LOCK_FILE);
        let lock_file = tokio::task::spawn_blocking(move || {
            let file = cashpilot_desktop_runtime::crypto::open_regular_lock_file(&lock_path, true)
                .map_err(|e| format!("failed to open config.json.lock: {e}"))?;
            let until = std::time::Instant::now() + SETTINGS_WAIT;
            while let Err(error) = file.try_lock() {
                match error {
                    std::fs::TryLockError::Error(e) => {
                        return Err(format!("failed to lock {CONFIG_LOCK_FILE}: {e}"));
                    }
                    _ if cancel.is_cancelled() => return Err("app has stopped".to_owned()),
                    _ if std::time::Instant::now() >= until => {
                        return Err(ERR_SETTINGS_LOCKED.to_owned());
                    }
                    _ => std::thread::sleep(std::time::Duration::from_millis(20)),
                }
            }
            Ok::<_, String>(file)
        })
        .await
        .map_err(|e| format!("config reload stopped: {e}"))??;
        let res = self.install_saved_config(&app_dir);
        let _ = lock_file.unlock();
        res
    }

    /// Install the saved config; the caller holds the config lock. Go keeps the
    /// config it holds when the file cannot be read, a missing file included.
    fn install_saved_config(&self, app_dir: &Path) -> Result<(), String> {
        let (cfg, found) = load_config(app_dir)?;
        if !found {
            return Ok(());
        }
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        core.config = cfg;
        Ok(())
    }

    /// E14: Compute the notification bell entries asynchronously without holding
    /// the lifecycle or store mutexes across engine I/O.
    pub async fn notifications(&self) -> Result<Vec<Notification>, String> {
        self.ready()?;
        let runtime_status = self.runtime_status().await;

        let (locale, joined, catalog_meta, ended, unlinked_devices, reminders, master_key) = {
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
                core.discontinued.clone(),
                core.unlinked_devices.clone(),
                reminders,
                Arc::clone(&core.master_key),
            )
        };

        let (deployments, earnings, pending_links, device_logins, images) = {
            let store_guard = self.lock_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "desktop store is closed".to_owned())?;
            let deployments = query_deployments(store)?;
            let earnings = query_latest_earnings(store, &ended)?;
            let pending_links = query_pending_device_links(store)?;
            let running = resolve_running_devices(store, &master_key, &deployments, &catalog_meta);
            let images = image_update_notifications(store, &locale, &deployments, &catalog_meta)?;
            (deployments, earnings, pending_links, running, images)
        };

        let (running_device_ids, unlinked_devices) =
            self.checked_devices(device_logins, unlinked_devices);
        let outdated = outdated_services(&deployments, &catalog_meta);
        let stalls = self.other_alerts(&locale, images)?;
        let (unsettled, told) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (core.unsettled.clone(), core.told.clone())
        };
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
            stalls: &stalls,
            unsettled: &unsettled,
            told: &told,
        }))
    }

    /// E01: Assemble the full `AppState` snapshot asynchronously matching Go `GetAppState`.
    pub async fn get_app_state(&self) -> Result<AppState, String> {
        self.ready()?;
        // Go `GetAppState` reads the saved config again (`remindersServer`). Other errors
        // keep the config it holds.
        match self.reload_config_off_worker().await {
            Err(error) if error == ERR_SETTINGS_LOCKED => return Err(error),
            _ => {}
        }
        let runtime_status = self.runtime_status().await;
        let isolation = Some(
            self.engines
                .lan_fence
                .status(self.cancellation_token())
                .await,
        );

        let (
            locale,
            cfg,
            env_proxied_only,
            hostname,
            catalog_meta,
            ended,
            unlinked_devices,
            reminders,
            master_key,
        ) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (
                core.active_locale.clone(),
                core.config.clone(),
                core.env_proxied_only,
                core.hostname.clone(),
                core.catalog_meta.clone(),
                core.discontinued.clone(),
                core.unlinked_devices.clone(),
                core.reminders.clone(),
                Arc::clone(&core.master_key),
            )
        };

        let (deployments, earnings, service_details, pending_links, device_logins, images) = {
            let store_guard = self.lock_store()?;
            let store = store_guard
                .as_ref()
                .ok_or_else(|| "desktop store is closed".to_owned())?;
            let mut deployments = query_deployments(store)?;
            self.fill_usage(&mut deployments);
            let earnings = query_latest_earnings(store, &ended)?;
            let service_details = query_service_details(store)?;
            let pending_links = query_pending_device_links(store)?;
            let running = resolve_running_devices(store, &master_key, &deployments, &catalog_meta);
            let images = image_update_notifications(store, &locale, &deployments, &catalog_meta)?;
            (
                deployments,
                earnings,
                service_details,
                pending_links,
                running,
                images,
            )
        };

        let (running_device_ids, unlinked_devices) =
            self.checked_devices(device_logins, unlinked_devices);
        let outdated = outdated_services(&deployments, &catalog_meta);
        let joined = cfg.mode == "follower";
        let active_reminders = if joined { Vec::new() } else { reminders };

        let bell = self.other_alerts(&locale, images)?;
        let (unsettled, told) = {
            let guard = self.lock_state()?;
            let core = require_ready(&guard)?;
            (core.unsettled.clone(), core.told.clone())
        };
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
            stalls: &bell,
            unsettled: &unsettled,
            told: &told,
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
                shown_address(&cfg.upstream_url)
                    .trim_end_matches('/')
                    .to_owned()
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
            proxied_only: proxied_only(env_proxied_only, cfg.proxied_only),
            ..RouteState::default()
        };

        Ok(AppState {
            config: DesktopConfigView::from(&cfg),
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
            balance_readers: Vec::new(),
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
            in_use: Vec::new(),
            in_use_unknown: Vec::new(),
            // Until they were read, no service counts as "not in use".
            in_use_all_unknown: true,
            not_offered: Vec::new(),
            not_ready: crate::not_ready::not_ready(&self.engines),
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

    /// Whether this computer runs services only through a proxy, with the setting read from
    /// `config.json` now. A file that is missing or cannot be read is an error and not "off":
    /// startup always leaves one.
    pub fn proxied_only(&self) -> Result<bool, RouteError> {
        let unknown = |err: String| RouteError {
            code: "setting_unknown",
            message: format!(
                "Could not read whether this computer runs services only through a proxy ({err})."
            ),
        };
        let (app_dir, env_on) = {
            let guard = self.lock_state().map_err(unknown)?;
            let core = require_ready(&guard).map_err(unknown)?;
            (core.app_dir.clone(), core.env_proxied_only)
        };
        if env_on {
            return Ok(true);
        }
        match load_config(&app_dir) {
            Ok((cfg, true)) => Ok(proxied_only(env_on, cfg.proxied_only)),
            Ok((_, false)) => Err(unknown("config.json is missing".to_owned())),
            Err(err) => Err(unknown(err)),
        }
    }

    /// Read the services of the catalog again: the user's own ones are in the store, which is not
    /// open yet when the start of the app reads the others.
    pub fn read_catalog_again(&self) -> Result<(), String> {
        let mut all = self.engines.catalog.entries();
        let mut guard = self.lock_state()?;
        let core = require_ready_mut(&mut guard)?;
        all.retain(|m| !core.discontinued.contains(&m.slug));
        core.catalog_meta = all;
        Ok(())
    }

    /// The proxy that the service's recorded route names, read from the store now.
    pub fn route_of(&self, slug: &str) -> Result<Option<i64>, RouteError> {
        self.with_store(|store| {
            store
                .connection()
                .query_row(
                    "SELECT proxy_id FROM routes WHERE slug = ?1",
                    [slug],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())
        })
        .and_then(|read| read)
        .map_err(|err| RouteError {
            code: "route_unknown",
            message: format!(
                "Could not read whether {} runs through a proxy ({err}), so it was not started from this computer's own IP.",
                self.service_name(slug)
            ),
        })
    }

    /// The services that have a recorded route, read from the store now.
    pub fn routed_services(&self) -> Result<BTreeSet<String>, String> {
        self.with_store(|store| {
            let mut stmt = store
                .connection()
                .prepare("SELECT slug FROM routes")
                .map_err(|e| e.to_string())?;
            let slugs = stmt
                .query_map([], |row| row.get(0))
                .map_err(|e| e.to_string())?;
            slugs.collect::<Result<_, _>>().map_err(|e| e.to_string())
        })
        .and_then(|read| read)
    }

    fn service_name(&self, slug: &str) -> String {
        let named = self.lock_state().ok().and_then(|guard| {
            let core = require_ready(&guard).ok()?;
            let entry = core.catalog_meta.iter().find(|m| m.slug == slug)?;
            Some(entry.name.clone())
        });
        named
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| slug.to_owned())
    }

    /// Execute a mutable closure against the live SQLite store (for Wave 1 crates and tests).
    ///
    /// Takes a writer permit before locking the store so reads are not blocked
    /// behind a writer waiting on an active purge, and direct writes inside `f`
    /// never overlap an in-process purge. Callbacks must not re-enter `DesktopApp`
    /// store methods.
    pub fn with_store_mut<T>(&self, f: impl FnOnce(&mut Store) -> T) -> Result<T, String> {
        self.ready()?;
        let _permit = self.acquire_write_permit()?;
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
    /// Takes a writer permit before locking the store. Callbacks receive
    /// `(&mut Store, &MasterKey)` directly and must not re-enter `DesktopApp`
    /// store methods.
    pub fn with_store_and_key_mut<T>(
        &self,
        f: impl FnOnce(&mut Store, &MasterKey) -> T,
    ) -> Result<T, String> {
        let key = self.master_key()?;
        let _permit = self.acquire_write_permit()?;
        let mut store_guard = self.lock_store()?;
        let store = store_guard
            .as_mut()
            .ok_or_else(|| "desktop store is closed".to_owned())?;
        Ok(f(store, &key))
    }

    fn acquire_write_permit(&self) -> Result<cashpilot_store_desktop::WritePermit, String> {
        let app_id = self as *const Self as usize;
        let already_held = HELD_STORE_APPS.with(|held| held.borrow().contains(&app_id));
        if already_held {
            return Err(
                "re-entrant DesktopApp store access is not permitted; use the borrowed &Store directly"
                    .to_owned(),
            );
        }
        let gate = {
            let slot = self
                .write_gate
                .lock()
                .map_err(|_| "desktop app write gate lock poisoned".to_owned())?;
            slot.clone()
                .ok_or_else(|| "desktop store is closed".to_owned())?
        };
        Ok(gate.acquire())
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

impl DirectStart for DesktopApp {
    fn direct_start_allowed(&self, slug: &str, leaving: Option<i64>) -> Result<(), RouteError> {
        // Before everything else: no setting and no route lets it run here.
        let record = self.secure_vm_record().clone();
        let (keeps, may_have) = record
            .map(|record| (record.keeps(slug), record.may_have(slug)))
            .unwrap_or_default();
        // One login never runs in the VM and here at once.
        let inside = match may_have {
            true => self.in_vm.get().and_then(|ask| ask(slug)),
            false => Some(false),
        };
        let refused = match inside {
            _ if keeps => Some(("in_secure_vm", "go.runtime.inSecureVM")),
            Some(true) => Some(("in_secure_vm", "go.linuxvm.takeOutFirst")),
            None => Some(("secure_vm_silent", "go.linuxvm.mayRunInVM")),
            Some(false) => None,
        };
        if let Some((code, key)) = refused {
            let name = self.service_name(slug);
            return Err(RouteError {
                code,
                message: i18n::say(key, &[("name", &name)]),
            });
        }
        // The route first: it can wait for the store, and the setting can change meanwhile. The
        // service's lock keeps the route as it is, but nothing keeps the setting.
        let route = if slug.is_empty() {
            Err(RouteError {
                code: "route_unknown",
                message: "It is not known which service this container is for, so it was not started from this computer's own IP.".to_owned(),
            })
        } else {
            self.route_of(slug)
        };
        if self.proxied_only().map_err(|err| RouteError {
            message: format!(
                "{} {} was not started.",
                err.message,
                self.service_name(slug)
            ),
            ..err
        })? {
            return Err(RouteError {
                code: "proxied_only",
                message: format!(
                    "This computer runs services only through a proxy, so {} was not started from its own IP. Deploy it with a route through one of your proxies.",
                    self.service_name(slug)
                ),
            });
        }
        match route? {
            Some(proxy) if leaving != Some(proxy) => Err(RouteError {
                code: "route_locked",
                message: format!(
                    "{} runs through a proxy on this computer. Confirm leaving its route to run it from this computer's own IP.",
                    self.service_name(slug)
                ),
            }),
            _ => Ok(()),
        }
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

/// How long a read of the state waits for another process that has locked the settings. The
/// window gives a read up after 45 s (`NO_ANSWER_MS` in `bridge/app.ts`), and
/// `EarningsApp::get_app_state` can wait twice.
const SETTINGS_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

fn lock_file_cancellable(
    file: &std::fs::File,
    name: &str,
    cancel: Option<&CancellationToken>,
) -> Result<(), String> {
    match cancel {
        Some(cancel) => loop {
            match file.try_lock() {
                Ok(()) => return Ok(()),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if cancel.is_cancelled() {
                        return Err("app has stopped".to_owned());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(format!("failed to lock {name}: {e}"));
                }
            }
        },
        None => file
            .lock()
            .map_err(|e| format!("failed to lock {name}: {e}")),
    }
}

fn with_config_lock_cancellable<T>(
    app_dir: &Path,
    cancel: Option<&CancellationToken>,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    std::fs::create_dir_all(app_dir).map_err(|e| format!("failed to create app dir: {e}"))?;
    let lock_path = app_dir.join(CONFIG_LOCK_FILE);
    let lock_file = cashpilot_desktop_runtime::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open config.json.lock: {e}"))?;
    lock_file_cancellable(&lock_file, CONFIG_LOCK_FILE, cancel)?;
    let res = f();
    let _ = lock_file.unlock();
    res
}

fn with_config_lock<T>(app_dir: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    with_config_lock_cancellable(app_dir, None, f)
}

/// Take `pairing.json.lock` before `config.json.lock` (matching Go `PublishPairing` and
/// `desktop-fleet`'s `PairingStore` lock order) so no pairing publication can interleave
/// across writers.
fn with_pairing_and_config_lock_cancellable<T>(
    app_dir: &Path,
    cancel: Option<&CancellationToken>,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    std::fs::create_dir_all(app_dir).map_err(|e| format!("failed to create app dir: {e}"))?;
    let pairing_lock_path = app_dir.join(PAIRING_LOCK_FILE);
    let pairing_lock =
        cashpilot_desktop_runtime::crypto::open_regular_lock_file(&pairing_lock_path, true)
            .map_err(|e| format!("failed to open {PAIRING_LOCK_FILE}: {e}"))?;
    lock_file_cancellable(&pairing_lock, PAIRING_LOCK_FILE, cancel)?;
    let res = with_config_lock_cancellable(app_dir, cancel, f);
    let _ = pairing_lock.unlock();
    res
}

fn with_pairing_and_config_lock<T>(
    app_dir: &Path,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    with_pairing_and_config_lock_cancellable(app_dir, None, f)
}

/// Where the account-wide keychain lock lives, from [`Keychain::account_lock_path`]:
/// `Ok(Some(path))` for a keychain shared across processes, `Ok(None)` for one private
/// to this process, `Err` when the lock cannot be located.
type KeychainLockPath = Result<Option<PathBuf>, String>;

/// Proof that the account-wide keychain lock is held. Dropping it releases the lock.
///
/// The OS keychain entries (pairing, pairing-alt, fleet key) are shared by every data
/// folder of one OS account, while `config.json.lock` locks only one folder. Every
/// read, decide, then set or delete sequence on a shared entry runs while this guard
/// lives, so a process using another data folder cannot change the entry between the
/// read and the write. Functions that mutate a shared entry take `&AccountKeychainGuard`.
///
/// Lock order: a data folder's `config.json.lock` ([`with_config_lock`]) first, then
/// this lock. Never take a folder lock while this guard lives, and never take this
/// lock twice: it is held per open file, so a second take on one thread waits forever.
struct AccountKeychainGuard {
    file: Option<std::fs::File>,
}

thread_local! {
    /// Cancellation for account-lock waits on this thread, set while a commit is admitted.
    static ACCOUNT_LOCK_CANCEL: RefCell<Option<CancellationToken>> = const { RefCell::new(None) };
}

/// Sets this thread's account-lock cancellation and restores the previous one on drop.
struct AccountLockCancelScope(Option<CancellationToken>);

impl AccountLockCancelScope {
    fn set(cancel: CancellationToken) -> Self {
        Self(ACCOUNT_LOCK_CANCEL.with(|c| c.borrow_mut().replace(cancel)))
    }
}

impl Drop for AccountLockCancelScope {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACCOUNT_LOCK_CANCEL.with(|c| *c.borrow_mut() = prev);
    }
}

/// An admitted commit: the commit gate stays open for shutdown until this drops.
struct Admitted<'a> {
    _scope: AccountLockCancelScope,
    _gate: std::sync::RwLockReadGuard<'a, bool>,
}

impl Drop for AccountKeychainGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
        }
    }
}

/// Take the account-wide keychain lock (see [`AccountKeychainGuard`]). It is the same
/// file-lock mechanism as `config.json.lock`, on a file shared by every data folder.
fn lock_account_keychain(path: &KeychainLockPath) -> Result<AccountKeychainGuard, String> {
    let path = match path {
        Ok(Some(path)) => path,
        Ok(None) => return Ok(AccountKeychainGuard { file: None }),
        Err(err) => {
            return Err(format!(
                "cannot lock the keychain entries shared by every data folder: {err}"
            ));
        }
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create the keychain lock folder: {e}"))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("failed to open the keychain lock: {e}"))?;
    match ACCOUNT_LOCK_CANCEL.with(|c| c.borrow().clone()) {
        // An admitted commit waits in short steps and stops when the app is cancelled.
        Some(cancel) => loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    if cancel.is_cancelled() {
                        return Err("app has stopped".to_owned());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(format!("failed to lock the keychain lock: {e}"));
                }
            }
        },
        None => file
            .lock()
            .map_err(|e| format!("failed to lock the keychain lock: {e}"))?,
    }
    Ok(AccountKeychainGuard { file: Some(file) })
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

fn write_config_atomic_report_published(
    app_dir: &Path,
    cfg: &DesktopConfig,
) -> Result<(), (bool, String)> {
    cashpilot_desktop_runtime::config::write_config_unlocked_report_published(app_dir, cfg)?;
    #[cfg(test)]
    if tests::take_fail_config_sync_after_publish() {
        return Err((
            true,
            "failed to write config.json: injected parent directory sync error after publish"
                .to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
fn write_config_atomic(app_dir: &Path, cfg: &DesktopConfig) -> Result<(), String> {
    cashpilot_desktop_runtime::config::write_config_unlocked(app_dir, cfg)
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
        /// Worker credential carried into the new revision (same server, key cleared).
        worker: String,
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
    let current_pairing: Option<Pairing> = match read_pairing_file(app_dir)? {
        Some(p) => {
            if p.revision.is_empty() {
                return Err("pairing.json has an empty revision".to_owned());
            }
            Some(p)
        }
        None => None,
    };

    let mut key_err: Option<String> = None;
    let mut superseded = false;
    let mut stored_cred: Option<PairingCredential> = None;

    if let Some(ref p) = current_pairing {
        if cfg.pairing_revision != p.revision {
            superseded = true;
            key_err = Some("pairing superseded by config.json".to_owned());
        } else {
            match read_pairing_owned_detailed(app_dir, backend) {
                Ok(Some((
                    _,
                    SlotCredentialRead {
                        cred: Some(cred),
                        override_err,
                        ..
                    },
                ))) => {
                    stored_cred = Some(cred);
                    // This folder's fallback may override the shared credential but could
                    // not be read, so the worker to carry forward is not known.
                    key_err = override_err;
                }
                Ok(Some((stored, SlotCredentialRead { cred: None, .. }))) => {
                    // The runtime reader turns an unavailable optional keychain into "no
                    // credential". Only a readable store confirms the worker is absent, so
                    // keep an unreadable one as a read error for the worker carry-over.
                    let owner = existing_pairing_owner_id(app_dir);
                    let account = if stored.alternate {
                        ACCOUNT_PAIRING_ALT
                    } else {
                        ACCOUNT_PAIRING
                    };
                    match backend.get(KEYRING_SERVICE, account) {
                        Ok(secret) if secret.expose().trim().is_empty() => {}
                        Ok(secret) => {
                            // If the store recovered between `read_pairing_owned_with_backend`
                            // and this check, recover the matching credential only when it is
                            // ours or an untagged legacy entry (never a foreign-tagged entry).
                            match parse_stored_pairing_credential(secret.expose()) {
                                Ok((parsed, entry_owner)) if parsed.revision == stored.revision => {
                                    let allowed = entry_owner.trim().is_empty()
                                        || (!owner.is_empty()
                                            && (entry_owner == owner
                                                || tag_folder_left(&entry_owner, &owner)));
                                    if allowed {
                                        stored_cred = Some(parsed);
                                    } else if owner.is_empty() {
                                        // A tagged entry while this folder's owner ID is
                                        // unreadable may be ours: its worker is unknown,
                                        // not absent.
                                        key_err = Some(format!(
                                            "cannot verify ownership of the {account} keychain entry while this data folder's owner ID is unreadable ({})",
                                            unreadable_owner_remediation(app_dir)
                                        ));
                                    }
                                }
                                Ok(_) => {}
                                Err(err) => {
                                    key_err = Some(err);
                                }
                            }
                        }
                        Err(KeychainError::NotFound) => {}
                        Err(err) => {
                            key_err = Some(format!("failed to read pairing credential: {err}"));
                        }
                    }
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

    // The window knows an old address only without its user name and password. That text
    // back means that the user did not change the row, so the stored address stays. Any
    // other text is a new server: it is checked, it replaces the stored address with all
    // its parts, and the old pairing ends as for every other change of the server.
    let effective_addr = if has_address && (address.is_empty() || address != shown_address(&before))
    {
        address.to_owned()
    } else {
        before.clone()
    };

    if effective_addr != before && !effective_addr.is_empty() {
        validate_new_server_url(&effective_addr).map_err(|err| {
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

    // Clearing only the enrolment key keeps the live worker for the same server. A new
    // server, a Leave, or a suspended pairing never carries the old worker forward.
    let keeps_worker =
        !left && !effective_addr.is_empty() && effective_addr == before && !current_suspended;
    // The worker to carry forward could not be read: publishing now would drop it from
    // the new revision for good, so report the read error instead.
    if keeps_worker && let Some(err) = key_err {
        return Err(err);
    }
    let worker = if keeps_worker {
        stored_worker.to_owned()
    } else {
        String::new()
    };

    let expected_revision = current_pairing
        .as_ref()
        .map(|p| p.revision.clone())
        .unwrap_or_default();

    Ok(PairingPlan::Publish {
        expected_revision,
        server_url: effective_addr,
        key: final_key,
        worker,
        left,
    })
}

/// Result of a settings save made under the config lock.
struct LockedSave {
    /// The config now on disk, to install as the live config.
    cfg: DesktopConfig,
    outcome: crate::settings::SaveSettingsOutcome,
    published_rev: Option<String>,
    /// Set when Leave left an untagged legacy shared keychain entry untouched.
    legacy_notice: Option<String>,
    /// Set when the pairing change committed but the other settings did not save.
    /// The pairing effects still run; the caller then receives this error.
    incomplete: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn save_settings_locked_with(
    app_dir: &Path,
    locale: &str,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    firewall_needed: bool,
    env_proxied_only: bool,
    secret_files: bool,
    values: &BTreeMap<String, String>,
    pairing_plan: &PairingPlan,
    write_pairing: impl FnOnce(&Path, &[u8]) -> Result<(), String>,
    write_final_config: impl FnOnce(&Path, &DesktopConfig) -> Result<(), (bool, String)>,
) -> Result<LockedSave, String> {
    let (disk_cfg, _) = load_config(app_dir)?;
    let mut next_cfg = disk_cfg.clone();
    let mut outcome = apply_settings(
        locale,
        &mut next_cfg,
        env_proxied_only,
        secret_files,
        values,
    )?;

    let PairingPlan::Publish {
        expected_revision,
        server_url,
        key,
        worker,
        left,
    } = pairing_plan
    else {
        // Nothing can take back a join that is complete. A join that goes back to another server
        // leaves this computer a member, so "on" does not wait there. Only a hub that was on
        // before that join comes back.
        if let Ok(Some(live)) = read_pairing_file(app_dir)
            && (live.revision == next_cfg.pairing_revision
                || (!live.server_url.is_empty() && disk_cfg.hub_note().is_none()))
        {
            next_cfg.set_hub_note(None);
        }
        return match write_final_config(app_dir, &next_cfg) {
            Ok(()) => Ok(LockedSave {
                cfg: next_cfg,
                outcome,
                published_rev: None,
                legacy_notice: None,
                incomplete: None,
            }),
            Err((true, err)) => Ok(LockedSave {
                cfg: next_cfg,
                outcome,
                published_rev: None,
                legacy_notice: None,
                incomplete: Some(err),
            }),
            Err((false, err)) => Err(err),
        };
    };

    // P3-A: Publish pairing against a clone of the pre-apply disk config so a failed
    // pairing.json write leaves every non-pairing setting untouched on disk (mirrors
    // Go app.go:1556-1565, which writes non-pairing settings only after PublishPairing).
    let mut marker_cfg = disk_cfg;
    let (rev, legacy_notice) = publish_pairing_locked_with_report(
        app_dir,
        backend,
        keychain_lock,
        firewall_needed,
        &mut marker_cfg,
        expected_revision,
        server_url,
        key,
        worker,
        *left,
        write_pairing,
    )?;
    next_cfg.upstream_url = marker_cfg.upstream_url.clone();
    next_cfg.pairing_revision = marker_cfg.pairing_revision.clone();
    next_cfg.mode = marker_cfg.mode.clone();
    // The pairing is complete, so nothing can take it back.
    next_cfg.set_hub_note(None);
    // Go applies this setting after publication, when Leave has switched back to lead.
    if next_cfg.mode == "follower" {
        next_cfg.fleet_server_enabled = false;
    } else if let Some(raw) = values.get("fleetServerEnabled") {
        next_cfg.fleet_server_enabled = raw.trim().eq_ignore_ascii_case("true");
    }
    outcome.pairing_left = *left;

    // The pairing is committed from here on. If the remaining settings fail to save,
    // report the committed pairing state (the marker config on disk) and its Leave, so
    // the caller still installs it and delivers its effects; if config.json was already
    // published before a post-rename durability error, install next_cfg so live state
    // matches disk.
    match write_final_config(app_dir, &next_cfg) {
        Ok(()) => Ok(LockedSave {
            cfg: next_cfg,
            outcome,
            published_rev: Some(rev),
            legacy_notice,
            incomplete: None,
        }),
        Err((true, err)) => Ok(LockedSave {
            cfg: next_cfg,
            outcome,
            published_rev: Some(rev),
            legacy_notice,
            incomplete: Some(err),
        }),
        Err((false, err)) => Ok(LockedSave {
            cfg: marker_cfg,
            outcome: crate::settings::SaveSettingsOutcome {
                pairing_left: *left,
                ..Default::default()
            },
            published_rev: Some(rev),
            legacy_notice,
            incomplete: Some(format!(
                "the pairing change was saved, but the other settings were not: {err}"
            )),
        }),
    }
}

fn pairing_slot(alternate: bool) -> (&'static str, &'static str) {
    if alternate {
        (ACCOUNT_PAIRING_ALT, FALLBACK_PAIRING_ALT)
    } else {
        (ACCOUNT_PAIRING, FALLBACK_PAIRING)
    }
}

/// Largest serialized pairing credential the fallback file reader accepts
/// (`cashpilot_config::secrets::read_key_file`, 64 KiB).
const PAIRING_CREDENTIAL_LIMIT: usize = 64 * 1024;

/// Pairing credential as Desktop 4.0 writes it: the runtime fields plus `owner`, the
/// client ID of the data folder that wrote it. The OS keychain slots are shared by
/// every data folder of one OS account; `owner` lets a folder leave another folder's
/// credential alone. Readers that do not know `owner` ignore it. With no owner, it
/// carries this build's `origin` instead, so a startup repair never takes it for the
/// untagged credential a Go 2.x carry-over stages
/// (`cashpilot_desktop_runtime::config::staged_by_go`).
struct OwnedPairingCredential<'a> {
    revision: &'a str,
    worker: &'a str,
    enrolment: &'a str,
    owner: &'a str,
}

impl serde::Serialize for OwnedPairingCredential<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut out = serializer.serialize_struct("OwnedPairingCredential", 4)?;
        out.serialize_field("revision", self.revision)?;
        out.serialize_field("worker", self.worker)?;
        out.serialize_field("enrolment", self.enrolment)?;
        if self.owner.is_empty() {
            out.serialize_field(
                "origin",
                cashpilot_desktop_runtime::config::UNTAGGED_CREDENTIAL_ORIGIN,
            )?;
        } else {
            out.serialize_field("owner", self.owner)?;
        }
        out.end()
    }
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct StoredSlot {
    #[serde(default)]
    revision: String,
    #[serde(default)]
    owner: String,
}

/// Decode a stored pairing credential together with its ownership tag.
/// An omitted or empty `owner` is treated as an untagged legacy entry; a malformed
/// `owner` (for example `null` or a non-string) is rejected as invalid JSON.
fn parse_stored_pairing_credential(raw: &str) -> Result<(PairingCredential, String), String> {
    let cred = serde_json::from_str::<PairingCredential>(raw)
        .map_err(|_| "invalid pairing credential JSON".to_owned())?;
    let slot = serde_json::from_str::<StoredSlot>(raw)
        .map_err(|_| "invalid pairing credential JSON".to_owned())?;
    Ok((cred, slot.owner))
}

/// Owner tag of this data folder's pairing credential: `<client ID>@<folder path>`.
/// A copy keeps the client ID file but lives at another path, so it never proves the
/// original's credential its own. A folder restored from a backup to the same path
/// keeps its tag. A folder moved to another path reclaims its old tag once no folder
/// at the old path holds its client ID ([`tag_folder_left`]). Empty when either part
/// cannot be read; an empty owner proves no shared entry its own and writes none
/// ([`SlotOwnership::OwnerUnknown`]).
fn pairing_owner_id(app_dir: &Path) -> String {
    let id = cashpilot_desktop_runtime::client_id::ClientIdentity::load_or_init(app_dir, None)
        .map(|id| id.id)
        .unwrap_or_default();
    match folder_path(app_dir) {
        Some(folder) if !id.is_empty() => format!("{id}@{folder}"),
        _ => String::new(),
    }
}

/// Read-only owner tag lookup for credential readers: validates an existing
/// `data/.client_id` without creating one or taking `data/.client_id.lock`.
fn existing_pairing_owner_id(app_dir: &Path) -> String {
    let id = cashpilot_desktop_runtime::client_id::ClientIdentity::validate_existing(app_dir)
        .ok()
        .flatten()
        .map(|id| id.id)
        .unwrap_or_default();
    match folder_path(app_dir) {
        Some(folder) if !id.is_empty() => format!("{id}@{folder}"),
        _ => String::new(),
    }
}

/// The canonical path of a folder, or its absolute path when it cannot be resolved.
/// Non-UTF-8 paths return `None` (fail closed) so two distinct paths can never collide
/// onto the same lossy ownership tag.
fn folder_path(dir: &Path) -> Option<String> {
    let path = std::fs::canonicalize(dir)
        .or_else(|_| std::path::absolute(dir))
        .ok()?;
    path.to_str().map(str::to_owned)
}

fn unreadable_owner_remediation(app_dir: &Path) -> &'static str {
    if folder_path(app_dir).is_none() {
        "the data folder path is not valid UTF-8; move the data folder to a valid UTF-8 path and retry"
    } else {
        "repair access to or restore the original data/.client_id and retry; if it cannot be restored, perform a separate reset with pairing credential cleanup rather than deleting it in place"
    }
}

/// Public owner tag for this data folder's shared keychain pairing slots (`<client ID>@<folder path>`),
/// or empty when the client ID or UTF-8 folder path cannot be read.
pub fn pairing_slot_owner_id(app_dir: &Path) -> String {
    pairing_owner_id(app_dir)
}

/// Outcome of [`clear_pairing_credential`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingSlotClearStatus {
    /// The slot's owned keychain entry and/or private fallback file was deleted.
    Cleared,
    /// The shared keychain entry was not proven to belong to this data folder, so it was
    /// left untouched (any private fallback file for this folder was still removed).
    NotOurs,
    /// Neither the shared keychain entry nor the private fallback file existed.
    Absent,
}

/// Write a pairing credential to `alternate`'s slot under the account-wide keychain lock
/// with fail-closed owner verification. Refuses to overwrite a shared entry tagged for
/// another data folder; routes to this folder's private fallback file when the optional
/// backend or local owner ID is unavailable, or when the shared slot holds an untagged
/// legacy entry (which is left untouched).
///
/// Caller must hold this folder's `pairing.json.lock` followed by `config.json.lock`;
/// this function neither stages nor rolls back `pairing.json` or `config.json`.
pub fn publish_pairing_credential(
    app_dir: &Path,
    keychain: &dyn Keychain,
    alternate: bool,
    revision: &str,
    worker: &str,
    enrolment: &str,
) -> Result<(), String> {
    let owner = pairing_owner_id(app_dir);
    let backend = KeychainBackendAdapter(keychain);
    let _account_lock = lock_account_keychain(&keychain.account_lock_path())?;
    let (account, fallback) = pairing_slot(alternate);
    let target: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend =
        match slot_ownership(&backend, alternate, &owner) {
            SlotOwnership::Absent | SlotOwnership::Ours(_) => &backend,
            SlotOwnership::BackendUnavailable | SlotOwnership::OwnerUnknown => &FallbackOnly,
            SlotOwnership::NotProvenOurs if slot_is_untagged_entry(&backend, account) => {
                &FallbackOnly
            }
            SlotOwnership::NotProvenOurs => {
                return Err(format!(
                    "the {account} keychain entry is not proven to belong to this data folder \
                     (another CashPilotClub Desktop data folder may use it); refusing to replace it"
                ));
            }
            SlotOwnership::Unknown => {
                return Err(format!(
                    "the {account} keychain entry cannot be read; refusing to replace it \
                     until its owner is known"
                ));
            }
        };
    let cred_json = serde_json::to_string(&OwnedPairingCredential {
        revision,
        worker,
        enrolment,
        owner: &owner,
    })
    .map_err(|e| format!("failed to serialize pairing credential: {e}"))?;
    if cred_json.len() > PAIRING_CREDENTIAL_LIMIT {
        return Err("the pairing key is too long to store".to_owned());
    }
    write_secret(target, app_dir, account, fallback, &Secret::new(cred_json))
}

/// Clear `alternate`'s pairing slot under the account-wide keychain lock with owner
/// verification: deletes a shared keychain entry only when proven owned by this data
/// folder, removes this folder's private fallback file, and returns an explicit
/// [`PairingSlotClearStatus`] or `Err` whenever a keychain read/delete or fallback
/// removal fails (never silent `Ok` on a failed or unavailable delete).
///
/// Caller must hold this folder's `pairing.json.lock` followed by `config.json.lock`;
/// this function neither stages nor rolls back `pairing.json` or `config.json`.
///
/// On `Err`, this folder's private fallback file has already been removed when possible.
pub fn clear_pairing_credential(
    app_dir: &Path,
    keychain: &dyn Keychain,
    alternate: bool,
) -> Result<PairingSlotClearStatus, String> {
    let (account, fallback) = pairing_slot(alternate);
    let remove_fallback = || -> Result<bool, String> {
        match std::fs::remove_file(app_dir.join(fallback)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("failed to remove fallback file {fallback}: {e}")),
        }
    };
    let err_with_fallback = |msg: String| -> String {
        match remove_fallback() {
            Ok(_) => msg,
            Err(fb_err) => format!("{msg}; {fb_err}"),
        }
    };
    let owner = pairing_owner_id(app_dir);
    let backend = KeychainBackendAdapter(keychain);
    let _account_lock = match lock_account_keychain(&keychain.account_lock_path()) {
        Ok(lock) => lock,
        Err(lock_err) => return Err(err_with_fallback(lock_err)),
    };
    match slot_ownership(&backend, alternate, &owner) {
        SlotOwnership::Ours(_) => {
            let deleted_kc = match cashpilot_desktop_runtime::keychain::KeychainBackend::delete(
                &backend,
                KEYRING_SERVICE,
                account,
            ) {
                Ok(()) => true,
                Err(KeychainError::NotFound) => false,
                Err(err) => {
                    return Err(err_with_fallback(format!(
                        "failed to delete {account} keychain entry: {err}"
                    )));
                }
            };
            let deleted_fb = remove_fallback()?;
            if deleted_kc || deleted_fb {
                Ok(PairingSlotClearStatus::Cleared)
            } else {
                Ok(PairingSlotClearStatus::Absent)
            }
        }
        SlotOwnership::Absent => {
            if remove_fallback()? {
                Ok(PairingSlotClearStatus::Cleared)
            } else {
                Ok(PairingSlotClearStatus::Absent)
            }
        }
        SlotOwnership::NotProvenOurs => {
            let _ = remove_fallback()?;
            Ok(PairingSlotClearStatus::NotOurs)
        }
        SlotOwnership::Unknown => Err(err_with_fallback(format!(
            "the {account} keychain entry cannot be read; cannot confirm retirement"
        ))),
        SlotOwnership::BackendUnavailable => Err(err_with_fallback(format!(
            "the {account} keychain backend is unavailable; cannot confirm retirement"
        ))),
        SlotOwnership::OwnerUnknown => Err(err_with_fallback(format!(
            "cannot verify ownership of the {account} keychain entry while this data folder's owner ID is unreadable ({})",
            unreadable_owner_remediation(app_dir)
        ))),
    }
}

/// Whether `tag` names this folder's client ID under another path that no longer
/// holds that client ID: this folder was moved, and the folder that wrote the tag is
/// gone. A live copy at the old path still holds the client ID, so it keeps its
/// credential. A path that is not valid Unicode, or that cannot be read, proves
/// nothing.
fn tag_folder_left(tag: &str, owner: &str) -> bool {
    let (Some((tag_id, tag_dir)), Some((own_id, own_dir))) =
        (tag.split_once('@'), owner.split_once('@'))
    else {
        return false;
    };
    if tag_id.is_empty() || tag_id != own_id || tag_dir == own_dir || tag_dir.contains('\u{FFFD}') {
        return false;
    }
    match cashpilot_desktop_runtime::client_id::ClientIdentity::validate_existing(Path::new(
        tag_dir,
    )) {
        Ok(None) => true,
        Ok(Some(found)) => found.id != tag_id,
        Err(_) => false,
    }
}

/// Read `pairing.json` and this data folder's matching pairing credential with owner
/// verification:
/// - accepts a shared keychain entry tagged as ours (exact owner or verified folder move);
/// - accepts an untagged legacy shared keychain entry with a matching revision as read-only
///   (never tagging or mutating it);
/// - ignores a shared entry tagged for another data folder and falls through to this
///   folder's private fallback file.
pub fn read_pairing_owned(
    app_dir: &Path,
    keychain: &dyn Keychain,
) -> Result<Option<(Pairing, Option<PairingCredential>)>, String> {
    let backend = KeychainBackendAdapter(keychain);
    read_pairing_owned_with_backend(app_dir, &backend)
}

fn read_pairing_owned_with_backend(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
) -> Result<Option<(Pairing, Option<PairingCredential>)>, String> {
    Ok(read_pairing_owned_detailed(app_dir, backend)?.map(|(pairing, read)| (pairing, read.cred)))
}

/// [`read_pairing_owned_with_backend`] with the details a save needs: whether this
/// folder's fallback could not be read beside a readable shared credential.
fn read_pairing_owned_detailed(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
) -> Result<Option<(Pairing, SlotCredentialRead)>, String> {
    let Some(pairing) = read_pairing_file(app_dir)? else {
        return Ok(None);
    };
    if pairing.revision.is_empty() {
        return Err("pairing.json has an empty revision".to_owned());
    }
    let read = read_slot_credential(app_dir, backend, pairing.alternate, &pairing.revision)?;
    Ok(Some((pairing, read)))
}

/// Whether a pairing key is stored for the server `cfg` names; `None` when that could not
/// be read, which must not look like "no key".
fn pairing_key_saved(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    cfg: &DesktopConfig,
) -> Option<bool> {
    let (pairing, read) = match read_pairing_owned_detailed(app_dir, backend) {
        Ok(Some(found)) => found,
        Ok(None) => return Some(false),
        Err(_) => return None,
    };
    if cfg.pairing_revision.is_empty() || pairing.revision != cfg.pairing_revision {
        return Some(false);
    }
    if read.cred.is_some_and(|cred| !cred.enrolment.is_empty()) {
        return Some(true);
    }
    // The keychain did not answer, or the file of this folder could not be read.
    (!read.shared_unknown && read.override_err.is_none()).then_some(false)
}

/// The credential this data folder uses for one pairing slot and revision.
struct SlotCredentialRead {
    cred: Option<PairingCredential>,
    /// This folder's fallback file could not be read beside a readable shared credential
    /// that it may override. `cred` then holds the shared credential, which read-only
    /// callers may show; a save that carries the worker forward must refuse.
    override_err: Option<String>,
    /// The shared entry could not be read or parsed, or it is tagged while this folder's
    /// owner ID is unreadable, so it may hold this folder's credential.
    shared_unknown: bool,
}

/// Pick this data folder's credential for `alternate`'s slot at `revision`. Every reader
/// of the pairing credential uses these rules, so they agree on which credential wins:
/// - a shared keychain entry tagged as ours (exact owner or verified folder move) wins,
///   unless this folder's same-revision fallback has a worker key: a key issued after the
///   join is saved only there (`PairingStore` in `desktop-fleet` reads it the same way);
/// - an untagged legacy shared entry is read-only; this folder's same-revision fallback
///   takes precedence over it;
/// - a shared entry tagged for another data folder is ignored;
/// - a tagged fallback whose owner cannot be checked (unreadable owner ID) is an error,
///   never "no credential", so a save cannot drop the worker it holds.
fn read_slot_credential(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    alternate: bool,
    revision: &str,
) -> Result<SlotCredentialRead, String> {
    let owner = existing_pairing_owner_id(app_dir);
    let (account, fallback) = pairing_slot(alternate);
    let read_matching_fallback = || -> Result<Option<PairingCredential>, String> {
        match read_secret(&FallbackOnly, app_dir, account, fallback) {
            Ok(Some(secret)) => {
                let (parsed, entry_owner) = parse_stored_pairing_credential(secret.expose())?;
                if parsed.revision != revision {
                    return Ok(None);
                }
                if entry_owner.trim().is_empty() {
                    return Ok(Some(parsed));
                }
                if owner.is_empty() {
                    return Err(format!(
                        "cannot verify ownership of {fallback} while this data folder's owner ID is unreadable ({})",
                        unreadable_owner_remediation(app_dir)
                    ));
                }
                Ok(
                    (entry_owner == owner || tag_folder_left(&entry_owner, &owner))
                        .then_some(parsed),
                )
            }
            Ok(None) => Ok(None),
            Err(err) => Err(format!("failed to read pairing credential: {err}")),
        }
    };
    let mut override_err = None;
    let mut shared_unknown = false;
    let cred = match backend.get(KEYRING_SERVICE, account) {
        Ok(secret) if !secret.expose().trim().is_empty() => {
            match parse_stored_pairing_credential(secret.expose()) {
                Ok((parsed, entry_owner)) if parsed.revision == revision => {
                    if entry_owner.trim().is_empty() {
                        // Untagged legacy entry: a matching owned/untagged private fallback
                        // written by this folder takes precedence; otherwise return the
                        // untagged entry read-only. An unreadable fallback leaves the
                        // shared credential readable and is reported to saves.
                        match read_matching_fallback() {
                            Ok(Some(fb)) => Some(fb),
                            Ok(None) => Some(parsed),
                            Err(err) => {
                                override_err = Some(err);
                                Some(parsed)
                            }
                        }
                    } else if !owner.is_empty()
                        && (entry_owner == owner || tag_folder_left(&entry_owner, &owner))
                    {
                        match read_matching_fallback() {
                            Ok(Some(fb)) if !fb.worker.trim().is_empty() => Some(fb),
                            Ok(_) => Some(parsed),
                            Err(err) => {
                                // A worker key in the shared entry still works on its own.
                                if parsed.worker.trim().is_empty() {
                                    override_err = Some(err);
                                }
                                Some(parsed)
                            }
                        }
                    } else {
                        // Foreign-tagged shared entry (or tagged entry while local owner is
                        // unreadable): ignore it and fall through to the private fallback.
                        shared_unknown = owner.is_empty();
                        read_matching_fallback()?
                    }
                }
                Ok(_) => read_matching_fallback()?,
                Err(err) => {
                    shared_unknown = true;
                    Some(read_matching_fallback()?.ok_or(err)?)
                }
            }
        }
        Ok(_) | Err(KeychainError::NotFound) => read_matching_fallback()?,
        Err(KeychainError::Unavailable(_)) if !backend.is_always_present() => {
            shared_unknown = true;
            read_matching_fallback()?
        }
        Err(err) => {
            shared_unknown = true;
            match read_matching_fallback()? {
                Some(found) => Some(found),
                None => return Err(format!("failed to read pairing credential: {err}")),
            }
        }
    };
    Ok(SlotCredentialRead {
        cred,
        override_err,
        shared_unknown,
    })
}

fn slot_is_untagged_entry(
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    account: &str,
) -> bool {
    backend
        .get(KEYRING_SERVICE, account)
        .ok()
        .and_then(|s| serde_json::from_str::<StoredSlot>(s.expose()).ok())
        .is_some_and(|s| s.owner.trim().is_empty())
}

/// Ownership classification for a local recovery marker (`PendingOwnedRetire` or
/// `PendingStagedSlot`) against this data folder's current owner tag.
enum MarkerOwnership {
    /// Exact match or verified folder move (old path no longer holds the same client ID).
    Ours,
    /// Current owner could not be resolved right now, or same client ID under another
    /// path that still holds that client ID or cannot be read. Fail closed: preserve
    /// the marker and do not mutate any shared keychain slot.
    Preserve,
    /// Malformed or belongs to a different client ID. Safe to clear our local marker.
    Foreign,
}

fn classify_marker_owner(record_owner: &str, current_owner: &str) -> MarkerOwnership {
    if record_owner.is_empty() {
        return MarkerOwnership::Foreign;
    }
    if current_owner.is_empty() {
        return MarkerOwnership::Preserve;
    }
    if record_owner == current_owner {
        return MarkerOwnership::Ours;
    }
    let (Some((rec_id, rec_dir)), Some((own_id, own_dir))) =
        (record_owner.split_once('@'), current_owner.split_once('@'))
    else {
        return MarkerOwnership::Foreign;
    };
    if rec_id.is_empty() || rec_id != own_id || rec_dir == own_dir || rec_dir.contains('\u{FFFD}') {
        return MarkerOwnership::Foreign;
    }
    if tag_folder_left(record_owner, current_owner) {
        MarkerOwnership::Ours
    } else {
        MarkerOwnership::Preserve
    }
}

/// Who holds a pairing slot, as far as this data folder can prove it.
///
/// The keychain slots are shared by every data folder of one OS account, and only
/// this folder's own fallback files are private to it. A shared entry is mutated only
/// when it is confirmed empty or proven to be this folder's: tagged with its owner ID
/// (or with its client ID under a path this folder left). Untagged legacy (Go 2.4)
/// entries are always treated as `NotProvenOurs`: never tagged or deleted on a revision
/// match alone, and kept intact while new writes route to this folder's private fallback.
#[derive(Debug, PartialEq, Eq)]
enum SlotOwnership {
    /// Confirmed empty.
    Absent,
    /// Proven to be this folder's credential, with the entry as it was read.
    Ours(Secret),
    /// Readable, but not proven to be this folder's: another folder's tag, or an
    /// untagged legacy entry whose revision alone cannot distinguish a copied folder.
    NotProvenOurs,
    /// The entry could not be read (locked, denied, undecodable): it may be anyone's.
    Unknown,
    /// The read failed on an optional backend (Linux without Secret Service, or a
    /// transient Secret Service error). The entry may still be another folder's, so it
    /// is never written or deleted; only this folder's fallback file is.
    BackendUnavailable,
    /// This folder's own owner tag could not be read (a damaged client ID file). It
    /// can prove no entry its own and can tag none it writes, so the shared entry is
    /// never written or deleted; only this folder's fallback file is.
    OwnerUnknown,
}

fn slot_ownership(
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    alternate: bool,
    owner: &str,
) -> SlotOwnership {
    if owner.is_empty() {
        return SlotOwnership::OwnerUnknown;
    }
    let (account, _) = pairing_slot(alternate);
    match backend.get(KEYRING_SERVICE, account) {
        Ok(secret) if secret.expose().trim().is_empty() => SlotOwnership::Absent,
        Ok(secret) => match serde_json::from_str::<StoredSlot>(secret.expose()) {
            Ok(slot) if !slot.owner.is_empty() => {
                if slot.owner == owner || tag_folder_left(&slot.owner, owner) {
                    SlotOwnership::Ours(secret)
                } else {
                    SlotOwnership::NotProvenOurs
                }
            }
            _ => SlotOwnership::NotProvenOurs,
        },
        Err(KeychainError::NotFound) => SlotOwnership::Absent,
        Err(KeychainError::Unavailable(_)) if !backend.is_always_present() => {
            SlotOwnership::BackendUnavailable
        }
        Err(_) => SlotOwnership::Unknown,
    }
}

/// The keychain as seen when its shared entry could not be read: reads report it
/// unavailable and writes are refused, so `read_secret` and `write_secret` use only
/// this folder's fallback file. A read error on an optional backend (Linux Secret
/// Service) can be transient, so it never proves the shared entry absent or ours, and
/// the shared entry is then never written.
struct FallbackOnly;

impl cashpilot_desktop_runtime::keychain::KeychainBackend for FallbackOnly {
    fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
        Err(KeychainError::Unavailable(
            "the shared keychain entry is not used".to_owned(),
        ))
    }
    fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable(
            "the shared keychain entry is not used".to_owned(),
        ))
    }
    fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
        Err(KeychainError::Unavailable(
            "the shared keychain entry is not used".to_owned(),
        ))
    }
    fn is_always_present(&self) -> bool {
        false
    }
}

/// User-facing notice and log text explaining that Leave left an untagged legacy
/// shared keychain entry untouched because ownership cannot be proven without a folder tag.
fn untagged_legacy_notice(account: &str) -> String {
    if cfg!(target_os = "macos") {
        return format!(
            "The pairing ended. Desktop kept the old key because it could not tell which data folder owns it. If this is your only data folder, search Keychain Access for {KEYRING_SERVICE}. Double-click each item with that name. Check the Account field. You can manually delete only the item whose Account is {account}."
        );
    }
    format!(
        "Left the pairing, but left the untagged legacy OS keychain entry ({KEYRING_SERVICE} / {account}) untouched because its owning data folder cannot be proven. If this is the only copy of your data folder, remove that entry manually from your OS keychain (macOS Keychain Access, Linux Secret Service, or Windows Credential Manager)."
    )
}

/// Classification of `alternate`'s shared keychain entry when Leave checks whether it
/// holds an untagged legacy (Go 2.4) entry for `revision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UntaggedLegacyCheck {
    /// Confirmed untagged legacy shared entry matching `revision`.
    Match,
    /// Confirmed absent, tagged, or holding a different revision.
    NotMatch,
    /// The shared keychain entry could not be read or parsed, so the legacy-notice check
    /// must remain retryable once the keychain recovers.
    Unknown,
}

fn check_untagged_legacy_for_revision(
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    alternate: bool,
    revision: &str,
) -> UntaggedLegacyCheck {
    if revision.is_empty() {
        return UntaggedLegacyCheck::NotMatch;
    }
    let (account, _) = pairing_slot(alternate);
    match backend.get(KEYRING_SERVICE, account) {
        Ok(secret) => {
            let raw = secret.expose().trim();
            if raw.is_empty() {
                UntaggedLegacyCheck::NotMatch
            } else {
                match serde_json::from_str::<StoredSlot>(raw) {
                    Ok(s) if s.owner.trim().is_empty() && s.revision == revision => {
                        UntaggedLegacyCheck::Match
                    }
                    Ok(_) => UntaggedLegacyCheck::NotMatch,
                    Err(_) => UntaggedLegacyCheck::Unknown,
                }
            }
        }
        Err(KeychainError::NotFound) => UntaggedLegacyCheck::NotMatch,
        Err(_) => UntaggedLegacyCheck::Unknown,
    }
}

/// Delete this folder's credential in `alternate`'s slot. The shared keychain entry is
/// deleted only when it is proven to be this folder's; this folder's own fallback file
/// is always removed.
fn clear_own_slot(
    _account_lock: &AccountKeychainGuard,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    app_dir: &Path,
    alternate: bool,
    owner: &str,
) {
    let (account, fallback) = pairing_slot(alternate);
    if matches!(
        slot_ownership(backend, alternate, owner),
        SlotOwnership::Ours(_)
    ) {
        let _ = backend.delete(KEYRING_SERVICE, account);
    }
    let _ = std::fs::remove_file(app_dir.join(fallback));
}

/// P2-4: After a publication commits, delete the previous slot's credential, delete the
/// new slot too when it must stay empty, and retire the pre-revision credentials
/// (Go pairing.go:114-130).
///
/// Untagged pairing slot entries carry no folder owner tag, so they are never deleted
/// here. The two pre-revision keychain accounts are deleted on every publication, as Go
/// does (pairing.go:118-123): they are shared by every data folder, and left in place
/// they would let a folder with no pairing.json carry over another folder's 1.x key.
/// They go only once pairing.json (written with fsync, then rename) reads back as
/// `published_revision`, so a publication that did not land keeps them. A failed
/// deletion is ignored, as in Go: config.json's marker already records the revision.
#[allow(clippy::too_many_arguments)]
fn retire_after_publication(
    account_lock: &AccountKeychainGuard,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    app_dir: &Path,
    prev_alternate: bool,
    new_alternate: bool,
    clear_new_slot: bool,
    owner: &str,
    published_revision: &str,
) {
    clear_own_slot(account_lock, backend, app_dir, prev_alternate, owner);
    if clear_new_slot {
        clear_own_slot(account_lock, backend, app_dir, new_alternate, owner);
    }
    if matches!(read_pairing_file(app_dir), Ok(Some(ref p)) if !published_revision.is_empty() && p.revision == published_revision)
    {
        for account in [
            cashpilot_desktop_runtime::keychain::ACCOUNT_LEGACY_ENROL,
            cashpilot_desktop_runtime::keychain::ACCOUNT_LEGACY_WORKER,
        ] {
            let _ = backend.delete(KEYRING_SERVICE, account);
        }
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
}

fn read_pairing_file(app_dir: &Path) -> Result<Option<Pairing>, String> {
    match cashpilot_desktop_runtime::crypto::read_regular_file_nonblocking(
        &app_dir.join(PAIRING_FILE),
    ) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|e| format!("invalid pairing.json, line {}", e.line())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("failed to read pairing.json: {e}")),
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn publish_pairing_locked_with(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    firewall_needed: bool,
    cfg: &mut DesktopConfig,
    expected_revision: &str,
    server_url: &str,
    key: &str,
    worker: &str,
    left: bool,
    write_pairing: impl FnOnce(&Path, &[u8]) -> Result<(), String>,
) -> Result<String, String> {
    publish_pairing_locked_with_report(
        app_dir,
        backend,
        keychain_lock,
        firewall_needed,
        cfg,
        expected_revision,
        server_url,
        key,
        worker,
        left,
        write_pairing,
    )
    .map(|(rev, _)| rev)
}

#[allow(clippy::too_many_arguments)]
fn publish_pairing_locked_with_report(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    firewall_needed: bool,
    cfg: &mut DesktopConfig,
    expected_revision: &str,
    server_url: &str,
    key: &str,
    worker: &str,
    left: bool,
    write_pairing: impl FnOnce(&Path, &[u8]) -> Result<(), String>,
) -> Result<(String, Option<String>), String> {
    let pairing_path = app_dir.join(PAIRING_FILE);
    let current_pairing = read_pairing_file(app_dir)?;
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
    // config.json names a revision that pairing.json does not: an earlier publication
    // wrote its config marker but has not completed. Its credential and staging record
    // must survive until it completes, so never publish over it. A save completes it
    // before planning, so this is reached only when one landed after that step, or when
    // it could not be completed. One Go staged in a folder with no pairing.json never
    // completes here (`cashpilot_desktop_runtime::config::interrupted_carry_over`): it
    // waits for the user to join or leave, so that publication replaces it, as in Go
    // (`pairing.go:74-112`).
    if !cfg.pairing_revision.is_empty()
        && cfg.pairing_revision != disk_rev
        && !(disk_rev.is_empty()
            && staged_untagged_for_revision(app_dir, backend, true, &cfg.pairing_revision)?
                == Some(true))
    {
        return Err(format!(
            "an earlier pairing change to revision {:?} has not completed (pairing.json is at {:?}); save again to complete it first",
            cfg.pairing_revision, disk_rev
        ));
    }
    // A first pairing keeps them until it is complete: they can be its source.
    if !disk_rev.is_empty() {
        remove_old_pairing_files(app_dir)?;
    }

    let mut rev_bytes = [0u8; 8];
    getrandom::fill(&mut rev_bytes)
        .map_err(|e| format!("failed to generate pairing revision: {e}"))?;
    let next_rev: String = rev_bytes.iter().map(|b| format!("{b:02x}")).collect();
    // P3-2: Mirror Go `Alternate: !current.Alternate` (pairing.go:86), so the first
    // publication (where current is absent / alternate == false) uses the alternate slot.
    let alternate = !current_pairing.as_ref().is_some_and(|p| p.alternate);
    let owner = pairing_owner_id(app_dir);

    // The ownership check, the credential write and the retirement below read and
    // change account-wide keychain entries; another data folder must not change them
    // in between. The caller holds this folder's config lock (lock order).
    let account_lock = lock_account_keychain(keychain_lock)?;
    // Untagged legacy (Go 2.4) shared keychain entries are never adopted or deleted on
    // revision match alone (NotProvenOurs). On Leave, detect whether the previous slot
    // holds an untagged legacy entry so we can log and surface manual-removal guidance
    // after Leave commits, while leaving the shared entry untouched. If the slot cannot
    // be read right now, record `check_legacy_notice` on the retirement ledger so recovery
    // surfaces the notice once the keychain recovers.
    let (mut legacy_notice, defer_legacy_notice) = if left {
        match current_pairing.as_ref() {
            Some(prev) => {
                match check_untagged_legacy_for_revision(backend, prev.alternate, &prev.revision) {
                    UntaggedLegacyCheck::Match => {
                        let (prev_account, _) = pairing_slot(prev.alternate);
                        (Some(untagged_legacy_notice(prev_account)), false)
                    }
                    UntaggedLegacyCheck::NotMatch => (None, false),
                    UntaggedLegacyCheck::Unknown => (None, true),
                }
            }
            None => (None, false),
        }
    } else {
        (None, false)
    };
    // Read any existing firewall retirement marker BEFORE staging a shared credential (on
    // both Leave and non-Leave saves) so an unreadable marker fails closed and a failed
    // second Leave restores the prior Leave's obligation on rollback.
    let prev_firewall_retire = if firewall_needed {
        read_firewall_retire_marker(app_dir)?
    } else {
        None
    };

    // Whenever advancing from an existing pairing revision (Leave, key clear, or credential
    // replacement), durably record the superseded slot before config.json/pairing.json
    // commits so a crash or failed post-commit keychain/fallback deletion is retried on the
    // next startup or save until cleanup is acknowledged. Never overwrite an unresolved
    // prior owned-slot retirement obligation, and refuse to advance if the owner ID is
    // unreadable while the previous shared entry is tagged, unparsable, or unreadable.
    let mut prev_owned_retires = read_owned_retire_markers(app_dir)?;
    if !prev_owned_retires.is_empty() {
        let (remaining, recovered_notice) = recover_owned_retirement_with_lock_report(
            &account_lock,
            app_dir,
            backend,
            &prev_owned_retires,
            &owner,
            &[disk_rev],
        );
        prev_owned_retires = remaining;
        if legacy_notice.is_none() {
            legacy_notice = recovered_notice;
        }
    }
    let mut active_owned_retires = prev_owned_retires.clone();
    let mut owned_retire_written = false;
    if let Some(ref prev) = current_pairing
        && !prev.revision.is_empty()
    {
        let (prev_account, prev_fallback) = pairing_slot(prev.alternate);
        if let Some(existing) = active_owned_retires.iter_mut().find(|r| {
            r.account == prev_account
                && r.fallback == prev_fallback
                && r.revision == prev.revision
                && matches!(
                    classify_marker_owner(&r.owner, &owner),
                    MarkerOwnership::Ours | MarkerOwnership::Preserve
                )
        }) {
            if defer_legacy_notice && !existing.check_legacy_notice {
                existing.check_legacy_notice = true;
                write_owned_retire_markers(app_dir, &active_owned_retires)?;
                owned_retire_written = true;
            }
        } else if owner.is_empty() {
            // A Leave or a cleared enrolment key must retire the old slot; with no readable
            // owner it cannot be journaled, so refuse when the old entry may be ours
            // and, for a key clear, still holds an enrolment key.
            if left || key.is_empty() {
                let tagged_or_unreadable = match backend.get(KEYRING_SERVICE, prev_account) {
                    Ok(secret) => {
                        let raw = secret.expose().trim();
                        if raw.is_empty() {
                            false
                        } else if left {
                            // Untagged legacy entries are NotProvenOurs and never deleted;
                            // refuse only if the shared entry is tagged or unparsable. This
                            // read can confirm an untagged entry the first check could not
                            // read: report it, since no record can defer the notice.
                            match serde_json::from_str::<StoredSlot>(raw) {
                                Ok(s) if s.owner.trim().is_empty() => {
                                    if defer_legacy_notice && s.revision == prev.revision {
                                        legacy_notice = Some(untagged_legacy_notice(prev_account));
                                    }
                                    false
                                }
                                Ok(_) | Err(_) => true,
                            }
                        } else {
                            // A key clear owes a retirement only when the old entry still
                            // holds an enrolment key; untagged entries are never deleted.
                            parse_stored_pairing_credential(raw)
                                .map(|(c, o)| !o.trim().is_empty() && !c.enrolment.is_empty())
                                .unwrap_or(true)
                        }
                    }
                    Err(KeychainError::NotFound) => false,
                    Err(_) => true,
                };
                if tagged_or_unreadable {
                    return Err(format!(
                        "cannot record owned pairing slot retirement while this data folder's owner ID is unreadable ({})",
                        unreadable_owner_remediation(app_dir)
                    ));
                }
            }
        } else {
            let rec = PendingOwnedRetire {
                account: prev_account.to_owned(),
                fallback: prev_fallback.to_owned(),
                revision: prev.revision.clone(),
                owner: owner.clone(),
                check_legacy_notice: defer_legacy_notice,
            };
            active_owned_retires.push(rec);
            write_owned_retire_markers(app_dir, &active_owned_retires)?;
            owned_retire_written = true;
        }
    }

    let restore_owned_markers = || {
        if owned_retire_written {
            if prev_owned_retires.is_empty() {
                clear_owned_retire_marker(app_dir);
            } else {
                let _ = write_owned_retire_markers(app_dir, &prev_owned_retires);
            }
        }
    };

    // A shared entry this publication wrote, with what it replaced, until the config
    // marker commits it. A known failure before the marker puts the old entry back.
    let mut staged: Option<StagedSlot> = None;
    let mut carry_over = None;
    // This folder's fallback file this publication wrote, with what it wrote, when the
    // credential went to the fallback only. A known failure before the config marker
    // removes it, so an uncommitted key is not left behind.
    let mut fallback_written: Option<(&'static str, String)> = None;
    if !server_url.is_empty() || !key.is_empty() {
        let (account, fallback) = pairing_slot(alternate);
        // An earlier publication's staged entry is cleaned up before this one stages:
        // the single staging record must not be overwritten while it still names an
        // uncommitted entry. Cleanup runs before the slot is read below, so the entry
        // this publication may replace is what cleanup left.
        // An unreadable record is reported below, only if this publication stages.
        if let Ok(Some(record)) = read_staged_marker(app_dir) {
            recover_staged_slot_with_lock(
                &account_lock,
                app_dir,
                backend,
                &record,
                &owner,
                &[disk_rev],
            );
        }
        // Only a confirmed empty or proven-own entry may be replaced. When the read
        // failed on an optional backend, the entry may be another folder's, so the
        // credential goes to this folder's fallback file only.
        let target: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend = match slot_ownership(
            backend, alternate, &owner,
        ) {
            SlotOwnership::Absent => {
                staged = Some(StagedSlot {
                    account,
                    previous: None,
                    written: String::new(),
                });
                backend
            }
            SlotOwnership::Ours(previous) => {
                staged = Some(StagedSlot {
                    account,
                    previous: Some(previous),
                    written: String::new(),
                });
                backend
            }
            SlotOwnership::BackendUnavailable | SlotOwnership::OwnerUnknown => &FallbackOnly,
            SlotOwnership::NotProvenOurs if slot_is_untagged_entry(backend, account) => {
                &FallbackOnly
            }
            SlotOwnership::NotProvenOurs => {
                restore_owned_markers();
                return Err(format!(
                    "the {account} keychain entry is not proven to belong to this data folder \
                         (another CashPilotClub Desktop data folder may use it); refusing to replace it"
                ));
            }
            SlotOwnership::Unknown => {
                restore_owned_markers();
                return Err(format!(
                    "the {account} keychain entry cannot be read; refusing to replace it \
                         until its owner is known"
                ));
            }
        };
        #[cfg(test)]
        tests::run_after_shared_slot_read_hook();
        let cred_json = serde_json::to_string(&OwnedPairingCredential {
            revision: &next_rev,
            worker,
            enrolment: key,
            owner: &owner,
        })
        .map_err(|e| {
            restore_owned_markers();
            format!("failed to serialize pairing credential: {e}")
        })?;
        // The fallback reader refuses files over 64 KiB, so a larger credential could be
        // committed but never read back. Refuse it before anything is written.
        if cred_json.len() > PAIRING_CREDENTIAL_LIMIT {
            restore_owned_markers();
            return Err("the pairing key is too long to store".to_owned());
        }
        if let Some(slot) = staged.as_mut() {
            match read_staged_marker(app_dir) {
                Ok(None) => {}
                Ok(Some(earlier)) => {
                    restore_owned_markers();
                    return Err(format!(
                        "an earlier pairing change staged revision {} in the {} keychain entry and its cleanup has not finished; \
                         refusing to stage another until it does (restart CashPilotClub Desktop or retry the save)",
                        earlier.revision, earlier.account
                    ));
                }
                Err(err) => {
                    restore_owned_markers();
                    return Err(err);
                }
            }
            if let Err(err) = write_staged_marker(app_dir, slot.account, &next_rev, &owner) {
                restore_owned_markers();
                return Err(err);
            }
            slot.written = cred_json.clone();
        }
        if disk_rev.is_empty() && !cfg.pairing_revision.is_empty() {
            carry_over = PendingCarryOver::preserve(app_dir, cfg, &next_rev).inspect_err(|_| {
                if staged.is_some() {
                    clear_staged_marker(app_dir);
                }
                restore_owned_markers();
            })?;
        }
        let written = cred_json.clone();
        if let Err(err) = write_secret(target, app_dir, account, fallback, &Secret::new(cred_json))
        {
            if let Some(slot) = staged.take() {
                slot.roll_back(app_dir, backend);
            }
            restore_owned_markers();
            return Err(roll_back_fallback(app_dir, None, carry_over.as_ref(), err));
        }
        if staged.is_none() {
            fallback_written = Some((fallback, written));
        }
        #[cfg(test)]
        tests::run_after_shared_slot_write_hook();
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
    let pairing_bytes = cashpilot_desktop_runtime::config::pairing_json(&pairing);

    // Persist the Leave firewall-retirement obligation (or carry an existing pending
    // obligation forward across any publication without a confirmed worker—including
    // key-only and URL-only saves) before config.json or pairing.json commits so a crash
    // cannot lose the removal obligation; if the marker cannot be written, refuse the
    // save before mutating either file.
    let has_confirmed_worker = !server_url.is_empty() && !worker.is_empty();
    let carry_firewall_retire = !has_confirmed_worker
        && prev_firewall_retire
            .as_ref()
            .is_some_and(|m| m.revision == disk_rev);
    let firewall_retire_written = if firewall_needed && (left || carry_firewall_retire) {
        let rule_id = prev_firewall_retire
            .as_ref()
            .filter(|m| carry_firewall_retire || (left && m.revision == disk_rev))
            .map(|m| m.rule_id.as_str())
            .unwrap_or(SERVER_COMMANDS_FIREWALL_RULE_ID);
        if let Err(err) = write_firewall_retire_marker(app_dir, &next_rev, rule_id) {
            if let Some(slot) = staged.take() {
                slot.roll_back(app_dir, backend);
            }
            restore_owned_markers();
            return Err(roll_back_fallback(
                app_dir,
                fallback_written.as_ref(),
                carry_over.as_ref(),
                err,
            ));
        }
        true
    } else {
        false
    };

    let restore_firewall_marker = || {
        if firewall_retire_written {
            if let Some(ref prev_fw) = prev_firewall_retire {
                let _ = write_firewall_retire_marker(app_dir, &prev_fw.revision, &prev_fw.rule_id);
            } else {
                clear_firewall_retire_marker_if_matching(app_dir, &next_rev);
            }
        }
    };

    // P2-3: Write config.json marker FIRST (Go pairing.go:102-113), then pairing.json,
    // restoring the previous config fields if pairing.json fails to write.
    let prev_upstream_url = cfg.upstream_url.clone();
    let prev_pairing_revision = cfg.pairing_revision.clone();
    let prev_mode = cfg.mode.clone();
    let prev_fleet_server_enabled = cfg.fleet_server_enabled;
    let prev_hub_note = cfg.hub_note();

    if server_url.is_empty() {
        cfg.mode = "lead".to_owned();
        cfg.set_hub_note(None);
    } else {
        cfg.mode = "follower".to_owned();
        cfg.hub_off_for_join(disk_rev, &next_rev, true);
    }
    cfg.upstream_url = server_url.to_owned();
    cfg.pairing_revision = next_rev.clone();

    match write_config_atomic_report_published(app_dir, cfg) {
        Ok(()) => {}
        Err((false, err)) => {
            cfg.upstream_url = prev_upstream_url;
            cfg.pairing_revision = prev_pairing_revision;
            cfg.mode = prev_mode;
            cfg.fleet_server_enabled = prev_fleet_server_enabled;
            cfg.set_hub_note(prev_hub_note);
            if let Some(slot) = staged.take() {
                slot.roll_back(app_dir, backend);
            }
            restore_owned_markers();
            restore_firewall_marker();
            return Err(roll_back_fallback(
                app_dir,
                fallback_written.as_ref(),
                carry_over.as_ref(),
                err,
            ));
        }
        Err((true, err)) => {
            // config.json was already renamed into place with `next_rev` before a
            // post-rename durability step (e.g. parent directory fsync) failed. Keep the
            // staged credential and recovery markers intact so the next save or startup
            // completes the publication cleanly.
            return Err(format!(
                "{err}; config.json already published revision {next_rev} and will be completed on the next save or start"
            ));
        }
    }

    if let Err(err) = write_pairing(&pairing_path, &pairing_bytes) {
        cfg.upstream_url = prev_upstream_url;
        cfg.pairing_revision = prev_pairing_revision;
        cfg.mode = prev_mode;
        cfg.fleet_server_enabled = prev_fleet_server_enabled;
        cfg.set_hub_note(prev_hub_note);
        return Err(match write_config_atomic_report_published(app_dir, cfg) {
            Ok(()) => {
                // Rollback of config.json is durable: put the shared entry back and
                // restore any markers modified by this publication.
                if let Some(slot) = staged.take() {
                    slot.roll_back(app_dir, backend);
                }
                restore_owned_markers();
                restore_firewall_marker();
                roll_back_fallback(
                    app_dir,
                    fallback_written.as_ref(),
                    carry_over.as_ref(),
                    format!("failed to write pairing.json: {err}"),
                )
            }
            // Rollback was not durably synced (either rename failed or post-rename dir
            // sync failed). Retain the staged credential and recovery records until
            // startup or the next save reconciles disk state.
            Err((_, restore_err)) => format!(
                "failed to write pairing.json: {err}; restoring config.json also failed: \
                 {restore_err}; the pairing change will be completed on the next save or start"
            ),
        });
    }

    // Only a committed publication with a confirmed worker supersedes a pending Leave
    // firewall retirement marker; a URL-only save with no worker carries it forward.
    if has_confirmed_worker && prev_firewall_retire.is_some() {
        clear_firewall_retire_marker(app_dir);
    }

    let prev_alt = current_pairing.as_ref().is_some_and(|p| p.alternate);
    retire_after_publication(
        &account_lock,
        backend,
        app_dir,
        prev_alt,
        alternate,
        server_url.is_empty() && key.is_empty(),
        &owner,
        &next_rev,
    );
    if !active_owned_retires.is_empty() {
        let (_, recovered_notice) = recover_owned_retirement_with_lock_report(
            &account_lock,
            app_dir,
            backend,
            &active_owned_retires,
            &owner,
            &[next_rev.as_str()],
        );
        if legacy_notice.is_none() {
            legacy_notice = recovered_notice;
        }
    }
    if staged.is_some() {
        clear_staged_marker(app_dir);
    }
    if let Some(ref notice) = legacy_notice {
        eprintln!("CashPilotClub Desktop: {notice}");
    }

    PendingCarryOver::committed(app_dir, &next_rev);
    Ok((next_rev, legacy_notice))
}

/// Pending shared-slot publication marker written before `write_secret` and cleared
/// once the publication commits or rolls back. Contains no secrets.
const STAGED_PAIRING_FILE: &str = ".pairing-staged.json";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingStagedSlot {
    account: String,
    revision: String,
    owner: String,
}

fn write_staged_marker(
    app_dir: &Path,
    account: &str,
    revision: &str,
    owner: &str,
) -> Result<(), String> {
    let record = PendingStagedSlot {
        account: account.to_owned(),
        revision: revision.to_owned(),
        owner: owner.to_owned(),
    };
    let json = serde_json::to_string(&record)
        .map_err(|e| format!("failed to serialize staged pairing marker: {e}"))?;
    write_secret(
        &FallbackOnly,
        app_dir,
        STAGED_PAIRING_FILE,
        STAGED_PAIRING_FILE,
        &Secret::new(json),
    )
    .map_err(|e| format!("failed to write staged pairing marker: {e}"))
}

fn clear_staged_marker(app_dir: &Path) {
    let _ = std::fs::remove_file(app_dir.join(STAGED_PAIRING_FILE));
}

/// Read one of this folder's recovery records (bounded, regular files only). Only a
/// missing file is absence: a blank file is returned as empty text, so the caller's
/// parse check keeps the file and reports it instead of a later save replacing it.
fn read_recovery_record(app_dir: &Path, name: &str) -> Result<Option<String>, String> {
    match read_secret(&FallbackOnly, app_dir, name, name) {
        Ok(Some(secret)) => Ok(Some(secret.expose().to_owned())),
        Ok(None) => match std::fs::symlink_metadata(app_dir.join(name)) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            _ => Ok(Some(String::new())),
        },
        Err(err) => Err(format!("failed to read {name}: {err}")),
    }
}

fn read_staged_marker(app_dir: &Path) -> Result<Option<PendingStagedSlot>, String> {
    let Some(raw) = read_recovery_record(app_dir, STAGED_PAIRING_FILE)? else {
        return Ok(None);
    };
    match serde_json::from_str::<PendingStagedSlot>(&raw) {
        Ok(record) => Ok(Some(record)),
        Err(_) => Err(format!(
            "failed to parse {STAGED_PAIRING_FILE}; the file was kept. Restore it from a backup, or confirm that its listed staged keychain entry is not pending cleanup before removing it"
        )),
    }
}

/// Pending owned-slot retirement marker written before a Leave commits `pairing.json`
/// and cleared only once both the shared keychain entry and private fallback file for
/// the retired revision are confirmed removed (or replaced). Contains no secrets.
const OWNED_RETIRE_FILE: &str = ".pairing-owned-retire.json";

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingOwnedRetire {
    account: String,
    fallback: String,
    revision: String,
    owner: String,
    /// True when Leave could not read `account` to check for an untagged legacy entry
    /// matching `revision`. Once the keychain is readable again, recovery reports the
    /// manual-removal notice if the entry is an untagged legacy match (without adopting
    /// or deleting it).
    #[serde(default, skip_serializing_if = "is_false")]
    check_legacy_notice: bool,
}

fn write_owned_retire_markers(
    app_dir: &Path,
    records: &[PendingOwnedRetire],
) -> Result<(), String> {
    if records.is_empty() {
        clear_owned_retire_marker(app_dir);
        return Ok(());
    }
    let json = serde_json::to_string(records)
        .map_err(|e| format!("failed to serialize owned retirement marker: {e}"))?;
    if json.len() > PAIRING_CREDENTIAL_LIMIT {
        return Err(format!(
            "owned retirement ledger exceeds {} KiB reader limit ({} bytes); resolve pending keychain retirements before leaving again",
            PAIRING_CREDENTIAL_LIMIT / 1024,
            json.len()
        ));
    }
    write_secret(
        &FallbackOnly,
        app_dir,
        OWNED_RETIRE_FILE,
        OWNED_RETIRE_FILE,
        &Secret::new(json),
    )
    .map_err(|e| format!("failed to write owned retirement marker: {e}"))
}

fn clear_owned_retire_marker(app_dir: &Path) {
    let _ = std::fs::remove_file(app_dir.join(OWNED_RETIRE_FILE));
}

fn read_owned_retire_markers(app_dir: &Path) -> Result<Vec<PendingOwnedRetire>, String> {
    let Some(raw) = read_recovery_record(app_dir, OWNED_RETIRE_FILE)? else {
        return Ok(Vec::new());
    };
    if let Ok(records) = serde_json::from_str::<Vec<PendingOwnedRetire>>(&raw) {
        return Ok(records);
    }
    if let Ok(single) = serde_json::from_str::<PendingOwnedRetire>(&raw) {
        return Ok(vec![single]);
    }
    Err(format!(
        "failed to parse {OWNED_RETIRE_FILE}; the file was kept. Restore it from a backup, or confirm that its listed keychain entries are not pending retirement before removing it"
    ))
}

struct OwnedRetireOutcome {
    done: bool,
    legacy_notice: Option<String>,
    legacy_checked: bool,
}

fn recover_single_owned_retirement(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    record: &PendingOwnedRetire,
    owner: &str,
    committed_revs: &[&str],
) -> OwnedRetireOutcome {
    if record.revision.is_empty()
        || committed_revs.contains(&record.revision.as_str())
        || (record.account != ACCOUNT_PAIRING && record.account != ACCOUNT_PAIRING_ALT)
        || (record.fallback != FALLBACK_PAIRING && record.fallback != FALLBACK_PAIRING_ALT)
    {
        return OwnedRetireOutcome {
            done: true,
            legacy_notice: None,
            legacy_checked: false,
        };
    }
    match classify_marker_owner(&record.owner, owner) {
        MarkerOwnership::Ours => {}
        MarkerOwnership::Preserve => {
            return OwnedRetireOutcome {
                done: false,
                legacy_notice: None,
                legacy_checked: false,
            };
        }
        MarkerOwnership::Foreign => {
            return OwnedRetireOutcome {
                done: true,
                legacy_notice: None,
                legacy_checked: false,
            };
        }
    }

    let mut legacy_notice = None;
    let mut legacy_checked = false;
    let keychain_done = match backend.get(KEYRING_SERVICE, &record.account) {
        Ok(secret) => {
            let raw = secret.expose().trim();
            if raw.is_empty() {
                legacy_checked = record.check_legacy_notice;
                true
            } else {
                match serde_json::from_str::<StoredSlot>(raw) {
                    Ok(slot) if slot.revision == record.revision => {
                        if !slot.owner.trim().is_empty()
                            && (slot.owner == owner
                                || slot.owner == record.owner
                                || tag_folder_left(&slot.owner, owner))
                        {
                            legacy_checked = record.check_legacy_notice;
                            matches!(
                                backend.delete(KEYRING_SERVICE, &record.account),
                                Ok(()) | Err(KeychainError::NotFound)
                            )
                        } else {
                            if record.check_legacy_notice && slot.owner.trim().is_empty() {
                                legacy_notice = Some(untagged_legacy_notice(&record.account));
                            }
                            legacy_checked = record.check_legacy_notice;
                            true
                        }
                    }
                    Ok(_) => {
                        legacy_checked = record.check_legacy_notice;
                        true
                    }
                    Err(_) => {
                        // What does not parse is no credential of any revision, so there is
                        // nothing to delete and nothing to tell the user about: a retry would
                        // read the same bytes for ever.
                        legacy_checked = record.check_legacy_notice;
                        true
                    }
                }
            }
        }
        Err(KeychainError::NotFound) => {
            legacy_checked = record.check_legacy_notice;
            true
        }
        Err(_) => {
            // Keep the marker (including when an optional Secret Service is temporarily
            // unavailable) so a later start or save retries once the keychain recovers.
            false
        }
    };

    let fallback_done = match read_secret(&FallbackOnly, app_dir, &record.account, &record.fallback)
    {
        Ok(Some(secret)) => {
            let matches_rev = serde_json::from_str::<StoredSlot>(secret.expose())
                .is_ok_and(|slot| slot.revision == record.revision);
            if matches_rev {
                match std::fs::remove_file(app_dir.join(&record.fallback)) {
                    Ok(()) => true,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                    Err(_) => false,
                }
            } else {
                true
            }
        }
        Ok(None) => true,
        Err(_) => false,
    };

    OwnedRetireOutcome {
        done: keychain_done && fallback_done,
        legacy_notice,
        legacy_checked,
    }
}

fn recover_owned_retirement_with_lock_report(
    _account_lock: &AccountKeychainGuard,
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    records: &[PendingOwnedRetire],
    owner: &str,
    committed_revs: &[&str],
) -> (Vec<PendingOwnedRetire>, Option<String>) {
    let mut remaining = Vec::new();
    let mut legacy_notice = None;
    let mut mutated = false;
    for record in records {
        let outcome =
            recover_single_owned_retirement(app_dir, backend, record, owner, committed_revs);
        if let Some(notice) = outcome.legacy_notice {
            eprintln!("CashPilotClub Desktop: {notice}");
            if legacy_notice.is_none() {
                legacy_notice = Some(notice);
            }
        }
        if !outcome.done {
            let mut kept = record.clone();
            if outcome.legacy_checked && kept.check_legacy_notice {
                kept.check_legacy_notice = false;
                mutated = true;
            }
            remaining.push(kept);
        }
    }
    if remaining.is_empty() {
        clear_owned_retire_marker(app_dir);
    } else if remaining.len() != records.len() || mutated {
        let _ = write_owned_retire_markers(app_dir, &remaining);
    }
    (remaining, legacy_notice)
}

#[cfg(test)]
fn recover_owned_retirement_with_lock(
    account_lock: &AccountKeychainGuard,
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    records: &[PendingOwnedRetire],
    owner: &str,
    committed_revs: &[&str],
) -> Vec<PendingOwnedRetire> {
    recover_owned_retirement_with_lock_report(
        account_lock,
        app_dir,
        backend,
        records,
        owner,
        committed_revs,
    )
    .0
}

fn filter_preserved_owned_records(
    records: Vec<PendingOwnedRetire>,
    owner: &str,
    committed_revs: &[&str],
) -> Vec<PendingOwnedRetire> {
    records
        .into_iter()
        .filter(|record| {
            !record.revision.is_empty()
                && !committed_revs.contains(&record.revision.as_str())
                && (record.account == ACCOUNT_PAIRING || record.account == ACCOUNT_PAIRING_ALT)
                && (record.fallback == FALLBACK_PAIRING || record.fallback == FALLBACK_PAIRING_ALT)
                && matches!(
                    classify_marker_owner(&record.owner, owner),
                    MarkerOwnership::Ours | MarkerOwnership::Preserve
                )
        })
        .collect()
}

fn recover_owned_retirement_locked(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    committed_revs: &[&str],
) -> Result<Option<String>, String> {
    let records = read_owned_retire_markers(app_dir)?;
    if records.is_empty() {
        return Ok(None);
    }
    let owner = pairing_owner_id(app_dir);
    let needs_lock = records.iter().any(|record| {
        !record.revision.is_empty()
            && !committed_revs.contains(&record.revision.as_str())
            && (record.account == ACCOUNT_PAIRING || record.account == ACCOUNT_PAIRING_ALT)
            && (record.fallback == FALLBACK_PAIRING || record.fallback == FALLBACK_PAIRING_ALT)
            && matches!(
                classify_marker_owner(&record.owner, &owner),
                MarkerOwnership::Ours
            )
    });
    if !needs_lock {
        let remaining = filter_preserved_owned_records(records, &owner, committed_revs);
        if remaining.is_empty() {
            clear_owned_retire_marker(app_dir);
        } else {
            let _ = write_owned_retire_markers(app_dir, &remaining);
        }
        return Ok(None);
    }
    let account_lock = match lock_account_keychain(keychain_lock) {
        Ok(lock) => lock,
        Err(err) => {
            eprintln!(
                "CashPilotClub Desktop: deferring startup owned pairing slot retirement: {err}"
            );
            return Ok(None);
        }
    };
    let (_, legacy_notice) = recover_owned_retirement_with_lock_report(
        &account_lock,
        app_dir,
        backend,
        &records,
        &owner,
        committed_revs,
    );
    Ok(legacy_notice)
}

/// Firewall rule identifier for inbound server commands.
const SERVER_COMMANDS_FIREWALL_RULE_ID: &str = "CashPilot.Desktop.ServerCommands";

/// Pending Leave firewall retirement marker written before `pairing.json` commits and
/// cleared only after the OS firewall provider acknowledges removal (or a newer pairing
/// revision supersedes the Leave). Contains no secrets.
const FIREWALL_RETIRE_FILE: &str = ".pairing-firewall-retire.json";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingFirewallRetirement {
    revision: String,
    rule_id: String,
}

fn write_firewall_retire_marker(
    app_dir: &Path,
    revision: &str,
    rule_id: &str,
) -> Result<(), String> {
    #[cfg(test)]
    if tests::should_fail_firewall_retire_write() {
        return Err(
            "failed to write firewall retirement marker: injected test I/O error".to_owned(),
        );
    }
    let record = PendingFirewallRetirement {
        revision: revision.to_owned(),
        rule_id: rule_id.to_owned(),
    };
    let json = serde_json::to_string(&record)
        .map_err(|e| format!("failed to serialize firewall retirement marker: {e}"))?;
    write_secret(
        &FallbackOnly,
        app_dir,
        FIREWALL_RETIRE_FILE,
        FIREWALL_RETIRE_FILE,
        &Secret::new(json),
    )
    .map_err(|e| format!("failed to write firewall retirement marker: {e}"))
}

fn clear_firewall_retire_marker(app_dir: &Path) {
    let _ = std::fs::remove_file(app_dir.join(FIREWALL_RETIRE_FILE));
}

fn read_firewall_retire_marker(
    app_dir: &Path,
) -> Result<Option<PendingFirewallRetirement>, String> {
    let Some(raw) = read_recovery_record(app_dir, FIREWALL_RETIRE_FILE)? else {
        return Ok(None);
    };
    match serde_json::from_str::<PendingFirewallRetirement>(&raw) {
        Ok(record) if !record.revision.is_empty() && !record.rule_id.is_empty() => Ok(Some(record)),
        _ => Err(format!(
            "failed to parse {FIREWALL_RETIRE_FILE}; the file was kept. Restore it from a backup, or confirm whether the {SERVER_COMMANDS_FIREWALL_RULE_ID} firewall rule still needs removal before removing it"
        )),
    }
}

fn clear_firewall_retire_marker_if_matching(app_dir: &Path, revision: &str) {
    if let Ok(Some(record)) = read_firewall_retire_marker(app_dir)
        && record.revision == revision
    {
        clear_firewall_retire_marker(app_dir);
    }
}

fn sync_dir_for_durability(dir: &Path) -> Result<(), String> {
    #[cfg(test)]
    if tests::should_fail_recovery_dir_sync() {
        return Err("injected recovery directory sync failure".to_owned());
    }
    #[cfg(unix)]
    {
        let f = std::fs::File::open(dir)
            .map_err(|e| format!("failed to open {} for sync: {e}", dir.display()))?;
        f.sync_all()
            .map_err(|e| format!("failed to sync {}: {e}", dir.display()))?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn recover_staged_slot_with_lock(
    _account_lock: &AccountKeychainGuard,
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    record: &PendingStagedSlot,
    owner: &str,
    committed_revs: &[&str],
) {
    if record.revision.is_empty()
        || record.owner.is_empty()
        || committed_revs.contains(&record.revision.as_str())
        || (record.account != ACCOUNT_PAIRING && record.account != ACCOUNT_PAIRING_ALT)
    {
        clear_staged_marker(app_dir);
        return;
    }
    if owner.is_empty() {
        // Owner ID could not be resolved right now (e.g. transient client-id failure).
        // Fail closed: keep the marker so a later start or save retries cleanup.
        return;
    }
    if record.owner != owner {
        clear_staged_marker(app_dir);
        return;
    }
    match backend.get(KEYRING_SERVICE, &record.account) {
        Ok(secret) => {
            let matches_staged = serde_json::from_str::<StoredSlot>(secret.expose())
                .is_ok_and(|slot| slot.revision == record.revision && slot.owner == record.owner);
            if !matches_staged {
                // Tag or revision mismatch: another folder's or a different revision's
                // entry sits in this slot, so hands off.
                clear_staged_marker(app_dir);
                return;
            }
            // Ensure the visible config/pairing revision rollback is durable on disk before
            // deleting the staged credential; if syncing the directory fails, keep both the
            // credential and its marker for the next attempt.
            if let Err(err) = sync_dir_for_durability(app_dir) {
                eprintln!(
                    "CashPilotClub Desktop: deferring staged pairing cleanup until config directory sync succeeds: {err}"
                );
                return;
            }
            if matches!(
                backend.delete(KEYRING_SERVICE, &record.account),
                Ok(()) | Err(KeychainError::NotFound)
            ) {
                clear_staged_marker(app_dir);
            }
        }
        Err(KeychainError::NotFound) => {
            clear_staged_marker(app_dir);
        }
        Err(_) => {
            // The store could not be read right now; keep the marker so a later start
            // or save retries cleanup once the store is readable.
        }
    }
}

fn recover_staged_slot_locked(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    committed_revs: &[&str],
) -> Result<(), String> {
    let Some(record) = read_staged_marker(app_dir)? else {
        return Ok(());
    };
    // Resolve this folder's owner before taking the account lock (lock order). A marker
    // copied from another folder carries that folder's owner tag; clear only our local
    // marker file and never touch the shared keychain entry.
    let owner = pairing_owner_id(app_dir);
    if record.revision.is_empty()
        || record.owner.is_empty()
        || committed_revs.contains(&record.revision.as_str())
        || (record.account != ACCOUNT_PAIRING && record.account != ACCOUNT_PAIRING_ALT)
    {
        clear_staged_marker(app_dir);
        return Ok(());
    }
    if owner.is_empty() {
        // Owner ID could not be resolved right now; fail closed and keep the marker.
        return Ok(());
    }
    if record.owner != owner {
        clear_staged_marker(app_dir);
        return Ok(());
    }
    // Startup staged-slot cleanup is best effort on account-lock failure: log a warning
    // and keep the marker so the next pairing save or startup retries once the lock is
    // available.
    let account_lock = match lock_account_keychain(keychain_lock) {
        Ok(lock) => lock,
        Err(err) => {
            eprintln!(
                "CashPilotClub Desktop: deferring startup staged pairing slot cleanup: {err}"
            );
            return Ok(());
        }
    };
    recover_staged_slot_with_lock(
        &account_lock,
        app_dir,
        backend,
        &record,
        &owner,
        committed_revs,
    );
    Ok(())
}

/// Restore a pending carry-over even if a successful shared write removed its
/// fallback. Otherwise remove only the value this publication wrote.
fn roll_back_fallback(
    app_dir: &Path,
    written: Option<&(&'static str, String)>,
    carry_over: Option<&PendingCarryOver>,
    cause: String,
) -> String {
    if let Some(previous) = carry_over {
        return match previous.restore(app_dir) {
            Ok(()) => cause,
            Err(err) => format!("{cause}; {err}"),
        };
    }
    let Some((fallback, value)) = written else {
        return cause;
    };
    if let Ok(Some(current)) = read_secret(&FallbackOnly, app_dir, "", fallback)
        && current.expose() == value.as_str()
    {
        let _ = std::fs::remove_file(app_dir.join(fallback));
    }
    cause
}

/// A shared pairing entry written by a publication that has not committed yet.
struct StagedSlot {
    account: &'static str,
    previous: Option<Secret>,
    written: String,
}

impl StagedSlot {
    /// Put back what the entry held before, if it still holds this publication's
    /// value. The caller holds the account lock, so no other folder wrote in between.
    /// Clears the durable staging marker once the shared entry no longer holds this
    /// staged value; keeps the marker if rollback fails so startup recovery retries.
    fn roll_back(
        self,
        app_dir: &Path,
        backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    ) {
        match backend.get(KEYRING_SERVICE, self.account) {
            Ok(current) if current.expose() == self.written => {}
            Ok(_) | Err(KeychainError::NotFound) => {
                clear_staged_marker(app_dir);
                return;
            }
            Err(_) => return,
        }
        let restored = match self.previous {
            Some(previous) => backend
                .set(KEYRING_SERVICE, self.account, &previous)
                .is_ok(),
            None => matches!(
                backend.delete(KEYRING_SERVICE, self.account),
                Ok(()) | Err(KeychainError::NotFound)
            ),
        };
        if restored {
            clear_staged_marker(app_dir);
        }
    }
}

/// Whether `alternate`'s slot holds a credential for `revision`, in the shared
/// keychain entry or in this folder's fallback file. A store that cannot be read
/// counts as holding it.
fn slot_holds_revision(
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    app_dir: &Path,
    alternate: bool,
    revision: &str,
) -> bool {
    let (account, fallback) = pairing_slot(alternate);
    let matches = |raw: &str| {
        serde_json::from_str::<StoredSlot>(raw)
            .map(|s| s.revision == revision)
            .unwrap_or(true)
    };
    let in_keychain = match backend.get(KEYRING_SERVICE, account) {
        Ok(secret) => !secret.expose().trim().is_empty() && matches(secret.expose()),
        Err(KeychainError::NotFound) => false,
        Err(KeychainError::Unavailable(_)) if !backend.is_always_present() => false,
        Err(_) => true,
    };
    // The bounded secret reader: an oversized or irregular file counts as unreadable
    // (holding the revision), never as missing, and is never read in full.
    let in_fallback = match read_secret(&FallbackOnly, app_dir, account, fallback) {
        Ok(Some(secret)) => matches(secret.expose()),
        Ok(None) => false,
        Err(_) => true,
    };
    in_keychain || in_fallback
}

/// Whether `alternate`'s slot holds the staged credential of an interrupted join to
/// `revision`, tagged with this folder's exact owner ID, in this folder's fallback file
/// or the shared keychain entry. The same proof as the fleet's
/// `PairingStore::repair_interrupted_publication`. A folder with no client ID, or a
/// path that is not UTF-8, proves nothing; an unreadable or invalid client ID, or a
/// store that cannot be read, is an error. `None` when the shared entry cannot be
/// checked now (`cashpilot_desktop_runtime::config::staged_keychain_entry`, the policy
/// both repairs share).
fn staged_join_proven(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    alternate: bool,
    revision: &str,
) -> Result<Option<bool>, String> {
    let id = cashpilot_desktop_runtime::client_id::ClientIdentity::validate_existing(app_dir)
        .map_err(|e| {
            format!(
                "cannot check the interrupted pairing change: {e} ({})",
                unreadable_owner_remediation(app_dir)
            )
        })?;
    let owner = match (id, folder_path(app_dir)) {
        (Some(id), Some(folder)) if !id.id.is_empty() => format!("{}@{folder}", id.id),
        _ => return Ok(Some(false)),
    };
    let proves = |raw: &str| {
        parse_stored_pairing_credential(raw)
            .is_ok_and(|(cred, tag)| cred.revision == revision && tag == owner)
    };
    staged_slot_check(app_dir, backend, alternate, proves)
}

/// Check the staged slot `alternate` with `holds`: this folder's fallback file first,
/// then the shared keychain entry under the policy both startup repairs share
/// (`cashpilot_desktop_runtime::config::staged_keychain_entry`). `None` when the entry
/// cannot be checked now; a store that cannot be read is an error.
fn staged_slot_check(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    alternate: bool,
    holds: impl Fn(&str) -> bool,
) -> Result<Option<bool>, String> {
    use cashpilot_desktop_runtime::config::StagedKeychainEntry;
    let (account, fallback) = pairing_slot(alternate);
    // The bounded secret reader: whitespace only reads as no value.
    let fallback_held = match read_secret(&FallbackOnly, app_dir, account, fallback) {
        Ok(Some(secret)) if holds(secret.expose()) => return Ok(Some(true)),
        Ok(found) => found.is_some(),
        Err(e) => {
            return Err(format!(
                "cannot check the staged pairing key in {fallback}: {e}"
            ));
        }
    };
    match cashpilot_desktop_runtime::config::staged_keychain_entry(backend, account, fallback_held)
    {
        Ok(StagedKeychainEntry::Entry(secret)) => Ok(Some(holds(secret.expose()))),
        Ok(StagedKeychainEntry::Absent) => Ok(Some(false)),
        Ok(StagedKeychainEntry::Unchecked) => Ok(None),
        Err(e) => Err(format!(
            "cannot check the staged pairing key in {account}: {e}"
        )),
    }
}

/// Whether `alternate`'s slot holds, in this folder's fallback file or the shared
/// keychain entry, the credential a Go 2.x publication stages for `revision` before it
/// marks `config.json` (`pairing.go:97-106`, `savePairingCredential` at
/// `pairing.go:297-305`, with no owner field): untagged, and without the origin this
/// build writes on an untagged credential
/// (`cashpilot_desktop_runtime::config::staged_by_go`). Only then do the shared 1.x
/// keychain accounts tie a carry-over to the interrupted publication. A store that
/// cannot be read is an error; `None` when the shared entry cannot be checked now
/// ([`staged_slot_check`]).
fn staged_untagged_for_revision(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    alternate: bool,
    revision: &str,
) -> Result<Option<bool>, String> {
    staged_slot_check(app_dir, backend, alternate, |raw| {
        cashpilot_desktop_runtime::config::staged_by_go(raw, revision)
    })
}

/// A publication finished by [`complete_interrupted_publication_locked`].
struct RecoveredPublication {
    revision: String,
    left: bool,
    /// True when a Leave or carried-forward unpaired firewall retirement must be
    /// delivered against `revision`.
    retire_firewall: bool,
    /// True when config and pairing already matched, and only a persisted Leave
    /// firewall retirement still awaits OS acknowledgement.
    firewall_only: bool,
    /// Set when interrupted Leave left an untagged legacy shared keychain entry untouched.
    legacy_notice: Option<String>,
}

/// Whether `alternate`'s slot holds a confirmed worker credential for `revision` (in the
/// shared keychain entry or this folder's fallback file). Used to distinguish a real
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerPresence {
    /// A readable credential for `revision` has a non-empty `worker` identity.
    Confirmed,
    /// Neither the shared keychain nor the private fallback holds a worker for `revision`.
    Absent,
    /// At least one credential store could not be read or parsed, so worker presence is unknown.
    Unknown,
}

/// Inspect whether `revision`'s pairing credential holds a non-empty `worker` identity,
/// separating confirmed absence from unreadable or unavailable credential stores. The
/// credential is chosen by the reader's ownership and precedence rules
/// ([`read_slot_credential`]), so a shared entry this folder's fallback overrides, or one
/// tagged for another folder, never counts.
fn slot_worker_presence(
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    app_dir: &Path,
    alternate: bool,
    revision: &str,
) -> WorkerPresence {
    match read_slot_credential(app_dir, backend, alternate, revision) {
        Ok(read) => {
            let has_worker = read
                .cred
                .as_ref()
                .is_some_and(|c| !c.worker.trim().is_empty());
            if read.override_err.is_some() {
                WorkerPresence::Unknown
            } else if has_worker {
                WorkerPresence::Confirmed
            } else if read.shared_unknown {
                WorkerPresence::Unknown
            } else {
                WorkerPresence::Absent
            }
        }
        Err(_) => WorkerPresence::Unknown,
    }
}

/// Complete a pairing publication whose config marker reached disk but whose
/// pairing.json did not (a crash, or a failed write whose rollback also failed).
///
/// The marker names the new revision and server, and the credential for it was written
/// before the marker, so finishing the publication needs no input from the user. The
/// caller holds the config lock. Returns `None` when config and pairing.json agree and
/// no persisted Leave firewall retirement is pending, or when the change stays inactive
/// and no file changes: its staged slot cannot be checked now
/// (`cashpilot_desktop_runtime::config::staged_keychain_entry`), or Go staged it and its
/// 1.x key is gone (`cashpilot_desktop_runtime::config::interrupted_carry_over`).
fn complete_interrupted_publication_locked(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    firewall_needed: bool,
) -> Result<Option<RecoveredPublication>, String> {
    complete_interrupted_publication_of(
        &ConfigSnapshot::read(app_dir)?,
        app_dir,
        backend,
        keychain_lock,
        firewall_needed,
    )
}

/// [`complete_interrupted_publication_locked`] for the settings that `settings` holds. When
/// `config.json` has others, it refuses before it writes anything.
fn complete_interrupted_publication_of(
    settings: &ConfigSnapshot,
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    firewall_needed: bool,
) -> Result<Option<RecoveredPublication>, String> {
    let check_unchanged = || {
        settings
            .check_unchanged(app_dir)
            .map_err(|e| texts::open_again(&e))
    };
    check_unchanged()?;
    let (cfg, exists) = (settings.config.clone(), settings.existed());
    if !exists || cfg.pairing_revision.is_empty() {
        if exists
            && let Ok(None) = read_pairing_file(app_dir)
            && let Err(err) = PendingCarryOver::recover(app_dir, &cfg, "")
        {
            eprintln!("Pairing recovery deferred: {err}");
        }
        recover_staged_slot_locked(app_dir, backend, keychain_lock, &[])?;
        let owned_legacy_notice =
            recover_owned_retirement_locked(app_dir, backend, keychain_lock, &[])?;
        return Ok(owned_legacy_notice.map(|notice| RecoveredPublication {
            revision: String::new(),
            left: false,
            retire_firewall: false,
            firewall_only: true,
            legacy_notice: Some(notice),
        }));
    }
    let prev = read_pairing_file(app_dir)?;
    let carry_over =
        PendingCarryOver::recover(app_dir, &cfg, prev.as_ref().map_or("", |p| &p.revision))
            .inspect_err(|err| eprintln!("Pairing recovery deferred: {err}"));
    if let Some(ref p) = prev
        && p.revision == cfg.pairing_revision
    {
        // Read the firewall marker first: the retirement cleanup below can consume a
        // deferred legacy notice, which an unreadable marker must not discard.
        let fw_marker = read_firewall_retire_marker(app_dir)?;
        recover_staged_slot_locked(
            app_dir,
            backend,
            keychain_lock,
            &[cfg.pairing_revision.as_str()],
        )?;
        let owned_legacy_notice = recover_owned_retirement_locked(
            app_dir,
            backend,
            keychain_lock,
            &[cfg.pairing_revision.as_str()],
        )?;
        if let Some(fw) = fw_marker {
            let worker_state = if p.server_url.is_empty() {
                WorkerPresence::Absent
            } else {
                slot_worker_presence(backend, app_dir, p.alternate, &p.revision)
            };
            match worker_state {
                WorkerPresence::Confirmed => {
                    // A confirmed follower revision with a live worker supersedes any pending
                    // Leave firewall retirement.
                    clear_firewall_retire_marker(app_dir);
                }
                WorkerPresence::Unknown => {
                    // Worker state could not be read: preserve the existing retirement marker
                    // without retargeting its revision and do not schedule firewall removal.
                    return Ok(owned_legacy_notice.map(|notice| RecoveredPublication {
                        revision: p.revision.clone(),
                        left: false,
                        retire_firewall: false,
                        firewall_only: true,
                        legacy_notice: Some(notice),
                    }));
                }
                WorkerPresence::Absent => {
                    if fw.revision == p.revision {
                        if firewall_needed {
                            return Ok(Some(RecoveredPublication {
                                revision: fw.revision,
                                left: true,
                                retire_firewall: true,
                                firewall_only: true,
                                legacy_notice: owned_legacy_notice,
                            }));
                        }
                    } else if firewall_needed {
                        // Still unpaired or URL-only with confirmed absence of a worker, and
                        // the revision advanced past the marker's revision: carry the marker
                        // forward to the current revision so removal remains guarded against a
                        // future confirmed rejoin. Startup carry is best effort: on write
                        // error, log and keep the existing marker so a later start retries.
                        if let Err(err) =
                            write_firewall_retire_marker(app_dir, &p.revision, &fw.rule_id)
                        {
                            eprintln!(
                                "CashPilotClub Desktop: deferring startup firewall retirement carry: {err}"
                            );
                            return Ok(owned_legacy_notice.map(|notice| RecoveredPublication {
                                revision: p.revision.clone(),
                                left: false,
                                retire_firewall: false,
                                firewall_only: true,
                                legacy_notice: Some(notice),
                            }));
                        }
                        return Ok(Some(RecoveredPublication {
                            revision: p.revision.clone(),
                            left: true,
                            retire_firewall: true,
                            firewall_only: true,
                            legacy_notice: owned_legacy_notice,
                        }));
                    }
                }
            }
        }
        return Ok(owned_legacy_notice.map(|notice| RecoveredPublication {
            revision: p.revision.clone(),
            left: false,
            retire_firewall: false,
            firewall_only: true,
            legacy_notice: Some(notice),
        }));
    }

    // The decision the fleet's repair also makes (`decide_interrupted_publication`): a
    // Leave stages no credential and completes; a join completes only when its staged
    // credential proves it (the slot the publication used holds the marker's revision,
    // tagged with this folder's exact owner ID). Otherwise config.json goes back to
    // where the publication started, as Go's rollback does, and the pairing that was
    // live stays live. Nothing changes when the owner ID or a credential store cannot
    // be read, so the next start retries, or when Go staged the credential and its 1.x
    // key is gone, so the user joins or leaves (`interrupted_carry_over`).
    let decision = cashpilot_desktop_runtime::config::decide_interrupted_publication(
        &cfg,
        prev.as_ref(),
        firewall_needed,
        |next| {
            cashpilot_desktop_runtime::config::interrupted_carry_over(
                app_dir,
                backend,
                &cfg.upstream_url,
                staged_untagged_for_revision(app_dir, backend, next.alternate, &next.revision)?,
            )
        },
        |next| {
            // An unsafe record cannot prove rollback. An independently proven
            // join or an explicit Leave can still complete.
            let proof = staged_join_proven(app_dir, backend, next.alternate, &next.revision);
            if carry_over.is_err() && !matches!(proof, Ok(Some(true))) {
                return Ok(None);
            }
            proof
        },
    )?;
    let carry_over = carry_over.ok().flatten();
    let pairing = match decision {
        cashpilot_desktop_runtime::config::InterruptedPublication::Complete(pairing) => pairing,
        // The staged slot cannot be checked now (the shared policy,
        // `cashpilot_desktop_runtime::config::staged_keychain_entry`), or Go staged it and
        // its 1.x key is gone (`interrupted_carry_over`). Leave the change inactive.
        cashpilot_desktop_runtime::config::InterruptedPublication::Unchecked => {
            // A pre-marker crash can leave a shared entry staged alongside
            // the restored carry-over, which otherwise waits indefinitely.
            if prev.is_none()
                && carry_over.is_none()
                && let Ok(Some(staged)) = read_staged_marker(app_dir)
                && staged.revision != cfg.pairing_revision
                && staged_untagged_for_revision(
                    app_dir,
                    &FallbackOnly,
                    true,
                    &cfg.pairing_revision,
                )? == Some(true)
            {
                recover_staged_slot_locked(
                    app_dir,
                    backend,
                    keychain_lock,
                    &[&cfg.pairing_revision],
                )?;
            }
            return Ok(None);
        }
        cashpilot_desktop_runtime::config::InterruptedPublication::RollBack(mut back) => {
            if let Some(previous) = carry_over {
                previous.restore_config(&mut back);
            }
            // The caller holds the config lock, but an earlier version does not ask for it.
            check_unchanged()?;
            cashpilot_desktop_runtime::config::write_config_unlocked(app_dir, &back)?;
            return complete_interrupted_publication_locked(
                app_dir,
                backend,
                keychain_lock,
                firewall_needed,
            );
        }
    };
    let alternate = pairing.alternate;

    // Read any pending staged-slot / retirement markers before advancing pairing.json so
    // an unreadable marker fails closed instead of being ignored.
    let staged_record = read_staged_marker(app_dir)?;
    let owned_records = read_owned_retire_markers(app_dir)?;

    let left =
        cfg.upstream_url.is_empty() && prev.as_ref().is_some_and(|p| !p.server_url.is_empty());
    let bytes = cashpilot_desktop_runtime::config::pairing_json(&pairing);

    // The check and the retirement below read and change account-wide entries. Take
    // the lock before pairing.json moves to the new revision: once it has, this
    // recovery is no longer pending, so a lock failure after that point would skip the
    // retirement and the Leave delivery for good. The owner is resolved first because
    // it takes its own lock.
    let owner = pairing_owner_id(app_dir);
    let account_lock = lock_account_keychain(keychain_lock)?;
    check_unchanged()?;
    let (mut legacy_notice, defer_legacy_notice) = if left {
        match prev.as_ref() {
            Some(p) => {
                match check_untagged_legacy_for_revision(backend, p.alternate, &p.revision) {
                    UntaggedLegacyCheck::Match => {
                        let (prev_account, _) = pairing_slot(p.alternate);
                        (Some(untagged_legacy_notice(prev_account)), false)
                    }
                    UntaggedLegacyCheck::NotMatch => (None, false),
                    UntaggedLegacyCheck::Unknown => (None, true),
                }
            }
            None => (None, false),
        }
    } else {
        (None, false)
    };

    // Preserve or append an owned-slot retirement marker whenever an interrupted
    // publication supersedes a prior revision so cleanup of an already-owned credential
    // is retried until acknowledged, without overwriting any unresolved prior owned-slot
    // obligation. Refuse if the owner ID is unreadable while the previous shared entry is
    // tagged, unparsable, or unreadable.
    let mut active_owned_records = owned_records;
    if let Some(ref p) = prev
        && !p.revision.is_empty()
    {
        let (prev_account, prev_fallback) = pairing_slot(p.alternate);
        if let Some(existing) = active_owned_records.iter_mut().find(|r| {
            r.account == prev_account
                && r.fallback == prev_fallback
                && r.revision == p.revision
                && matches!(
                    classify_marker_owner(&r.owner, &owner),
                    MarkerOwnership::Ours | MarkerOwnership::Preserve
                )
        }) {
            if defer_legacy_notice && !existing.check_legacy_notice {
                existing.check_legacy_notice = true;
                write_owned_retire_markers(app_dir, &active_owned_records)?;
            }
        } else if owner.is_empty() {
            if left {
                let tagged_or_unreadable = match backend.get(KEYRING_SERVICE, prev_account) {
                    Ok(secret) => {
                        let raw = secret.expose().trim();
                        if raw.is_empty() {
                            false
                        } else {
                            // Untagged legacy entries are NotProvenOurs and never deleted;
                            // refuse only if the shared entry is tagged or unparsable. This
                            // read can confirm an untagged entry the first check could not
                            // read: report it, since no record can defer the notice.
                            match serde_json::from_str::<StoredSlot>(raw) {
                                Ok(s) if s.owner.trim().is_empty() => {
                                    if defer_legacy_notice && s.revision == p.revision {
                                        legacy_notice = Some(untagged_legacy_notice(prev_account));
                                    }
                                    false
                                }
                                Ok(_) | Err(_) => true,
                            }
                        }
                    }
                    Err(KeychainError::NotFound) => false,
                    Err(_) => true,
                };
                if tagged_or_unreadable {
                    return Err(format!(
                        "cannot record owned pairing slot retirement while completing interrupted Leave with an unreadable owner ID ({})",
                        unreadable_owner_remediation(app_dir)
                    ));
                }
            }
        } else {
            let rec = PendingOwnedRetire {
                account: prev_account.to_owned(),
                fallback: prev_fallback.to_owned(),
                revision: p.revision.clone(),
                owner: owner.clone(),
                check_legacy_notice: defer_legacy_notice,
            };
            active_owned_records.push(rec);
            write_owned_retire_markers(app_dir, &active_owned_records)?;
        }
    }

    // Reuse an existing readable, valid firewall marker when it already names the target
    // revision so interrupted Leave recovery does not fail on a redundant rewrite.
    // Keep unparseable/unreadable markers intact by propagating errors.
    let existing_fw_retire = if firewall_needed {
        read_firewall_retire_marker(app_dir)?
    } else {
        None
    };
    let worker_state = if cfg.upstream_url.is_empty() {
        WorkerPresence::Absent
    } else {
        slot_worker_presence(backend, app_dir, alternate, &cfg.pairing_revision)
    };
    let has_confirmed_worker = worker_state == WorkerPresence::Confirmed;
    let fw_already_target = existing_fw_retire
        .as_ref()
        .is_some_and(|m| m.revision == cfg.pairing_revision);
    // Only carry forward and schedule firewall removal when worker absence is confirmed.
    // When worker state is Unknown, preserve the existing marker without retargeting it.
    let carry_fw_retire = worker_state == WorkerPresence::Absent
        && existing_fw_retire.as_ref().is_some_and(|m| {
            m.revision == cfg.pairing_revision
                || prev.as_ref().is_some_and(|p| m.revision == p.revision)
        });
    if firewall_needed && (left || carry_fw_retire) && !fw_already_target {
        let rule_id = existing_fw_retire
            .as_ref()
            .filter(|_| carry_fw_retire)
            .map(|m| m.rule_id.as_str())
            .unwrap_or(SERVER_COMMANDS_FIREWALL_RULE_ID);
        write_firewall_retire_marker(app_dir, &cfg.pairing_revision, rule_id)?;
    }
    write_file_atomic(&app_dir.join(PAIRING_FILE), &bytes)
        .map_err(|e| format!("failed to complete the interrupted pairing change: {e}"))?;
    if has_confirmed_worker && existing_fw_retire.is_some() {
        clear_firewall_retire_marker(app_dir);
    }
    // A credential for the recovered revision may sit in the shared keychain entry or
    // only in this folder's fallback file (a headless Linux install). Each store is
    // checked on its own; an unreadable store counts as a match, so recovery never
    // deletes a credential it could not see.
    // Only a Leave retires the new slot, so only a Leave reads it.
    let retire_new = cfg.upstream_url.is_empty()
        && !slot_holds_revision(backend, app_dir, alternate, &cfg.pairing_revision);
    retire_after_publication(
        &account_lock,
        backend,
        app_dir,
        prev.as_ref().is_some_and(|p| p.alternate),
        alternate,
        retire_new,
        &owner,
        &cfg.pairing_revision,
    );
    if !active_owned_records.is_empty() {
        let (_, recovered_notice) = recover_owned_retirement_with_lock_report(
            &account_lock,
            app_dir,
            backend,
            &active_owned_records,
            &owner,
            &[cfg.pairing_revision.as_str()],
        );
        if legacy_notice.is_none() {
            legacy_notice = recovered_notice;
        }
    }
    if let Some(record) = staged_record {
        recover_staged_slot_with_lock(
            &account_lock,
            app_dir,
            backend,
            &record,
            &owner,
            &[cfg.pairing_revision.as_str()],
        );
    }
    if let Some(ref notice) = legacy_notice {
        eprintln!("CashPilotClub Desktop: {notice}");
    }
    PendingCarryOver::committed(app_dir, &cfg.pairing_revision);
    Ok(Some(RecoveredPublication {
        revision: cfg.pairing_revision,
        left,
        retire_firewall: left || carry_fw_retire,
        firewall_only: false,
        legacy_notice,
    }))
}

/// Canonicalize a pairing server URL for post-enrolment equality checks (lowercase
/// scheme and host, normalized default port, trimmed trailing slash).
fn canonical_pairing_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    match url::Url::parse(trimmed) {
        Ok(u) => u.as_str().trim_end_matches('/').to_owned(),
        Err(_) => trimmed.to_owned(),
    }
}

/// After an enroller reports success, require that it committed a new pairing revision
/// for the requested server, with a credential for that revision. The caller holds the
/// pairing and config locks.
fn verify_enrolled_pairing_locked(
    app_dir: &Path,
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    req: &JoinRequest,
    previous: Option<&Pairing>,
    receipt: &str,
) -> Result<(), String> {
    let (cfg, _) = load_config(app_dir)?;
    let (committed, has_worker) = match read_pairing_owned_with_backend(app_dir, backend)? {
        Some((p, Some(cred))) => {
            let server = canonical_pairing_url(&p.server_url);
            // The enroller's receipt binds the success to the generation this request
            // committed, not to whichever enrolment published last for the server.
            let ok = !receipt.is_empty()
                && p.revision == receipt
                && p.revision == cfg.pairing_revision
                && previous.is_none_or(|prev| prev.revision != p.revision)
                && server == canonical_pairing_url(&req.url)
                && canonical_pairing_url(&cfg.upstream_url) == server
                && (cred.enrolment == req.key || !cred.worker.is_empty());
            (ok, !cred.worker.trim().is_empty())
        }
        _ => (false, false),
    };
    if committed {
        if has_worker {
            // A confirmed follower join with a worker supersedes any pending Leave
            // firewall retirement marker.
            clear_firewall_retire_marker(app_dir);
        }
        Ok(())
    } else {
        Err("pairing enrolment reported success, but no matching pairing was published".to_owned())
    }
}

/// Resolve the master key under the account keychain lock, so two data folders
/// starting together never both mint a key into the shared entry. Without the lock no
/// key is read or minted.
fn resolve_startup_master_key(
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    app_dir: &Path,
    db: Option<&rusqlite::Connection>,
    allow_mint: bool,
) -> Result<
    (
        cashpilot_desktop_runtime::keychain::ResolvedMasterKey,
        cashpilot_desktop_runtime::keychain::CiphertextScanStats,
    ),
    VerifyKeyError,
> {
    let _account_lock = lock_account_keychain(keychain_lock)
        .map_err(|e| VerifyKeyError::Key(MasterKeyError::KeychainLocked(e)))?;
    resolve_master_key_verified_with_stats(backend, app_dir, db, allow_mint)
}

fn ensure_fleet_api_key(
    backend: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    keychain_lock: &KeychainLockPath,
    app_dir: &Path,
) -> Result<String, String> {
    // The fleet key entry is account-wide: read it and mint it under one lock, so two
    // data folders starting together keep one key.
    let _account_lock = lock_account_keychain(keychain_lock)?;
    // Only a confirmed missing shared entry may receive a new key. A read error on an
    // optional backend may hide another folder's key, so the new key then goes to this
    // folder's fallback file only; any other read error refuses.
    let shared_absent = match backend.get(KEYRING_SERVICE, ACCOUNT_FLEET_KEY) {
        Ok(secret) if !secret.expose().trim().is_empty() => {
            return Ok(secret.expose().trim().to_owned());
        }
        Ok(_) | Err(KeychainError::NotFound) => true,
        Err(KeychainError::Unavailable(_)) if !backend.is_always_present() => false,
        Err(err) => return Err(err.to_string()),
    };
    if let Some(secret) = read_secret(
        &FallbackOnly,
        app_dir,
        ACCOUNT_FLEET_KEY,
        FALLBACK_FLEET_KEY,
    )
    .map_err(|e| e.to_string())?
    {
        let val = secret.expose().trim().to_owned();
        if !val.is_empty() {
            return Ok(val);
        }
    }
    #[cfg(test)]
    tests::run_after_shared_slot_read_hook();
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| format!("failed to generate fleet key: {e}"))?;
    let key = URL_SAFE_NO_PAD.encode(raw);
    let target: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend = if shared_absent {
        backend
    } else {
        &FallbackOnly
    };
    write_secret(
        target,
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

/// The device of each service here, with the saved credentials that name it.
fn resolve_running_devices(
    store: &Store,
    key: &MasterKey,
    deployments: &[DeploymentRecord],
    meta: &[CatalogEntryMeta],
) -> BTreeMap<String, (String, BTreeMap<String, String>)> {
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
            let trimmed = id.trim().to_owned();
            if !trimmed.is_empty() {
                out.insert(dep.slug.clone(), (trimmed, creds));
            }
        }
    }
    out
}

fn outdated_services(deployments: &[DeploymentRecord], meta: &[CatalogEntryMeta]) -> Vec<String> {
    let by_slug: BTreeMap<&str, &CatalogEntryMeta> =
        meta.iter().map(|m| (m.slug.as_str(), m)).collect();
    let mut out = Vec::new();
    // A program without Docker has the address of its download where the others have an image.
    for dep in deployments.iter().filter(|d| d.runtime != "native") {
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
            "SELECT slug, container_id, name, image, status, runtime,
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
                custom_image: row.get(6)?,
                instances: row.get(7)?,
                wallet_address: row.get(8)?,
                created_at: row.get(9)?,
                updated_at: row.get(10)?,
                ..DeploymentRecord::default()
            })
        })
        .map_err(|e| format!("failed to map deployments: {e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("failed to read deployment row: {e}"))?);
    }
    Ok(out)
}

/// The latest reading of each platform that did not end (`StartupOptions::discontinued`).
fn query_latest_earnings(
    store: &Store,
    ended: &BTreeSet<String>,
) -> Result<Vec<EarningsRecord>, String> {
    let ended = serde_json::json!(ended).to_string();
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT e.platform, e.balance, e.currency, e.error, e.error_kind, e.fx_rate_usd, e.created_at
             FROM earnings e
             INNER JOIN (
                 SELECT platform, MAX(id) AS max_id FROM earnings
                 WHERE platform NOT IN (SELECT value FROM json_each(?1))
                 GROUP BY platform
             ) latest ON e.id = latest.max_id
             ORDER BY e.platform ASC",
        )
        .map_err(|e| format!("failed to query latest earnings: {e}"))?;
    let rows = stmt
        .query_map([ended], |row| {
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
    use cashpilot_desktop_runtime::config::CONFIG_FILE;

    thread_local! {
        static AFTER_CONFIG_COMMIT: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
        static AFTER_SHARED_SLOT_READ: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        static AFTER_SHARED_SLOT_WRITE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Test hook run once, on the thread that set it, after a shared keychain entry was
    /// read and before the decision based on that read is written.
    pub(super) fn run_after_shared_slot_read_hook() {
        if let Some(f) = AFTER_SHARED_SLOT_READ.with(|h| h.borrow_mut().take()) {
            f();
        }
    }

    /// Test hook run once, on the thread that set it, after a shared keychain entry was
    /// written and before the config marker is written.
    pub(super) fn run_after_shared_slot_write_hook() {
        if let Some(f) = AFTER_SHARED_SLOT_WRITE.with(|h| h.borrow_mut().take()) {
            f();
        }
    }

    /// Test hook run after a config write reaches disk and before it is installed.
    pub(super) fn run_after_config_commit_hook() {
        AFTER_CONFIG_COMMIT.with(|h| {
            if let Some(f) = h.borrow_mut().as_mut() {
                f();
            }
        });
    }

    fn test_engines() -> (
        Engines,
        Arc<FakeKeychain>,
        Arc<crate::traits::FakeUpstreamProvider>,
    ) {
        use crate::traits::*;
        let keychain = Arc::new(FakeKeychain::default());
        let upstream = Arc::new(FakeUpstreamProvider::default());
        let engines = Engines {
            runtime: Arc::new(FakeContainerRuntime::default()),
            lan_fence: Arc::new(FakeLanFence::default()),
            keychain: Arc::clone(&keychain) as Arc<dyn Keychain>,
            registrar: Arc::new(FakeServiceRegistrar::default()),
            firewall: Arc::new(FakeFirewall::default()),
            pairing: Arc::new(FakePairingEnroller::default()),
            catalog: Arc::new(FakeCatalogProvider::default()),
            scheduler: Arc::new(FakeSchedulerProvider::default()),
            upstream: Arc::clone(&upstream) as Arc<dyn UpstreamProvider>,
        };
        (engines, keychain, upstream)
    }

    thread_local! {
        static FAIL_RECOVERY_DIR_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static FAIL_FIREWALL_RETIRE_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static FAIL_CONFIG_SYNC_AFTER_PUBLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    pub(super) fn should_fail_recovery_dir_sync() -> bool {
        FAIL_RECOVERY_DIR_SYNC.with(|f| f.get())
    }

    struct FailRecoveryDirSyncGuard;
    impl FailRecoveryDirSyncGuard {
        fn enable() -> Self {
            FAIL_RECOVERY_DIR_SYNC.with(|f| f.set(true));
            Self
        }
    }
    impl Drop for FailRecoveryDirSyncGuard {
        fn drop(&mut self) {
            FAIL_RECOVERY_DIR_SYNC.with(|f| f.set(false));
        }
    }

    pub(super) fn should_fail_firewall_retire_write() -> bool {
        FAIL_FIREWALL_RETIRE_WRITE.with(|f| f.get())
    }

    pub(super) fn take_fail_config_sync_after_publish() -> bool {
        FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.replace(false))
    }

    struct FailConfigSyncAfterPublishGuard;
    impl FailConfigSyncAfterPublishGuard {
        fn enable() -> Self {
            FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(true));
            Self
        }
    }
    impl Drop for FailConfigSyncAfterPublishGuard {
        fn drop(&mut self) {
            FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(false));
        }
    }

    struct FailFirewallRetireWriteGuard;
    impl FailFirewallRetireWriteGuard {
        fn enable() -> Self {
            FAIL_FIREWALL_RETIRE_WRITE.with(|f| f.set(true));
            Self
        }
    }
    impl Drop for FailFirewallRetireWriteGuard {
        fn drop(&mut self) {
            FAIL_FIREWALL_RETIRE_WRITE.with(|f| f.set(false));
        }
    }

    fn live_config(app: &DesktopApp) -> DesktopConfig {
        let guard = app.lock_state().unwrap();
        require_ready(&guard).unwrap().config.clone()
    }

    /// Seed a follower pairing in slot 0 with a worker and enrolment credential.
    fn seed_follower(dir: &Path, kc: &FakeKeychain) -> Pairing {
        let pairing = Pairing {
            revision: "rev-live-1".to_owned(),
            server_url: "https://hub.example.test:8443".to_owned(),
            suspended: false,
            alternate: false,
            firewall_program: String::new(),
            remove_firewall: false,
        };
        std::fs::write(
            dir.join(PAIRING_FILE),
            serde_json::to_vec_pretty(&pairing).unwrap(),
        )
        .unwrap();
        let cfg = DesktopConfig {
            mode: "follower".to_owned(),
            upstream_url: pairing.server_url.clone(),
            pairing_revision: pairing.revision.clone(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir, &cfg).unwrap();
        let owner = pairing_owner_id(dir);
        let cred = OwnedPairingCredential {
            revision: &pairing.revision,
            worker: "wk-live",
            enrolment: "en-live",
            owner: &owner,
        };
        crate::traits::Keychain::set(
            kc,
            KEYRING_SERVICE,
            ACCOUNT_PAIRING,
            &Secret::new(serde_json::to_string(&cred).unwrap()),
        )
        .unwrap();
        pairing
    }

    fn start_in(opts: StartupOptions) -> Result<(), String> {
        DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink)).startup(opts)
    }

    /// An earlier version saves its settings between the decision and our save. They were
    /// not copied, so they stay as they are and the next start takes them over.
    #[test]
    fn settings_that_the_start_decision_did_not_see_are_never_saved() {
        use cashpilot_desktop_runtime::fault::set_hook;
        let dir = tempfile::TempDir::new().unwrap();
        let mut opts = StartupOptions::new(dir.path());
        opts.env
            .insert("CASHPILOT_PROXIED_ONLY".to_owned(), "true".to_owned());
        let config = dir.path().join("config.json");
        let old = r#"{"timezone":"Europe/Madrid"}"#;
        let late = config.clone();
        set_hook(Some(Box::new(move |point| {
            if point == "written .client_id" {
                std::fs::write(&late, old).unwrap();
            }
            Ok(())
        })));
        let refused = start_in(opts);
        set_hook(None);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), old);
        let why = refused.unwrap_err();
        assert!(why.contains("Open CashPilotClub again"), "{why}");
    }

    /// Settings that appear between the decision and the save were not looked at.
    #[test]
    fn settings_that_change_after_the_start_decision_are_never_replaced() {
        use cashpilot_desktop_runtime::fault::set_hook;
        let dir = tempfile::TempDir::new().unwrap();
        let config = dir.path().join("config.json");
        let other = r#"{"timezone":"Europe/Madrid"}"#;
        let (late, mut decisions) = (config.clone(), 0);
        set_hook(Some(Box::new(move |point| {
            decisions += usize::from(point.starts_with("decided "));
            if point.starts_with("decided ") && decisions == 2 {
                std::fs::write(&late, other).unwrap();
            }
            Ok(())
        })));
        let refused = start_in(StartupOptions::new(dir.path()));
        set_hook(None);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), other);
        let why = refused.unwrap_err();
        assert!(why.contains("Open CashPilotClub again"), "{why}");
    }

    /// A backup of an older config.json comes back between the decision and the recovery of an
    /// interrupted pairing change. Nobody copied it, so neither the way back nor the end of
    /// that change writes anything.
    #[test]
    fn settings_that_the_start_decision_did_not_see_never_reach_the_pairing_recovery() {
        use cashpilot_desktop_runtime::fault::set_hook;
        for (what, url) in [("back", "https://other.example.test"), ("end", "")] {
            let dir = tempfile::TempDir::new().unwrap();
            start_in(StartupOptions::new(dir.path())).unwrap();
            seed_follower(dir.path(), &FakeKeychain::default());
            let config = dir.path().join("config.json");
            let restored = format!(
                r#"{{"timezone":"Europe/Madrid","pairingRevision":"rev-new","upstreamUrl":"{url}"}}"#
            );
            // What is there besides the settings and the log.
            let others = || {
                let mut found = BTreeMap::new();
                for entry in std::fs::read_dir(dir.path()).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_file() && path != config {
                        found.insert(path.clone(), std::fs::read(&path).unwrap());
                    }
                }
                found
            };
            let before = others();
            assert!(before.contains_key(&dir.path().join(PAIRING_FILE)));
            let (late, text, mut decisions) = (config.clone(), restored.clone(), 0);
            set_hook(Some(Box::new(move |point| {
                decisions += usize::from(point.starts_with("decided "));
                if point.starts_with("decided ") && decisions == 1 {
                    std::fs::write(&late, &text).unwrap();
                }
                Ok(())
            })));
            let refused = start_in(StartupOptions::new(dir.path()));
            set_hook(None);
            assert_eq!(
                std::fs::read_to_string(&config).unwrap(),
                restored,
                "{what}"
            );
            assert_eq!(others(), before, "{what}");
            let why = refused.unwrap_err();
            assert!(why.contains("Open CashPilotClub again"), "{what}: {why}");
        }
    }

    /// Each step of the recovery that writes compares the settings itself: at the entry, before
    /// the way back and before the end of the change.
    #[test]
    fn each_step_of_the_pairing_recovery_compares_the_settings_before_it_writes() {
        /// Another program saves its settings while the recovery reads the keychain.
        struct SavesMeanwhile<'a> {
            slots: SharedSlots,
            config: &'a Path,
        }
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for SavesMeanwhile<'_> {
            fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
                std::fs::write(self.config, OTHER).unwrap();
                self.slots.get(service, account)
            }
            fn set(&self, service: &str, account: &str, v: &Secret) -> Result<(), KeychainError> {
                self.slots.set(service, account, v)
            }
            fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
                self.slots.delete(service, account)
            }
            fn is_always_present(&self) -> bool {
                self.slots.is_always_present()
            }
        }
        const OTHER: &str = r#"{"timezone":"Europe/Madrid"}"#;
        for step in ["entry", "back", "end"] {
            let dir = tempfile::TempDir::new().unwrap();
            start_in(StartupOptions::new(dir.path())).unwrap();
            let live = seed_follower(dir.path(), &FakeKeychain::default());
            let config = dir.path().join("config.json");
            // Only a pending change has a step after the entry.
            let mut cfg = load_config(dir.path()).unwrap().0;
            if step == "entry" {
                cfg.pairing_revision.clear();
            } else {
                cfg.pairing_revision = "rev-new".to_owned();
            }
            save_config(dir.path(), &cfg).unwrap();
            let slots = SharedSlots::default();
            if step == "end" {
                // The new key is there, so the change is completed.
                let owner = pairing_owner_id(dir.path());
                let staged = OwnedPairingCredential {
                    revision: "rev-new",
                    worker: "wk-new",
                    enrolment: "en-new",
                    owner: &owner,
                };
                let alternate = pairing_slot(!live.alternate).0;
                slots.put(alternate, &serde_json::to_string(&staged).unwrap());
            }
            let pairing = std::fs::read(dir.path().join(PAIRING_FILE)).unwrap();
            let decided = ConfigSnapshot::read(dir.path()).unwrap();
            if step == "entry" {
                std::fs::write(&config, OTHER).unwrap();
            }
            let backend = SavesMeanwhile {
                slots,
                config: &config,
            };
            let refused = complete_interrupted_publication_of(
                &decided,
                dir.path(),
                &backend,
                &Ok(None),
                false,
            );
            assert_eq!(std::fs::read_to_string(&config).unwrap(), OTHER, "{step}");
            assert_eq!(
                std::fs::read(dir.path().join(PAIRING_FILE)).unwrap(),
                pairing,
                "{step}"
            );
            assert!(!backend.slots.mutated(""), "{step}");
            let why = refused.map(|_| ()).expect_err(step);
            assert!(
                why.contains("another program changed config.json"),
                "{step}: {why}"
            );
        }
    }

    /// Not even the log is written into a folder whose paths lead somewhere else.
    #[cfg(unix)]
    #[test]
    fn a_folder_with_a_link_gets_no_log() {
        let dir = tempfile::TempDir::new().unwrap();
        let elsewhere = tempfile::TempDir::new().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), dir.path().join("data")).unwrap();
        let why = start_in(StartupOptions::new(dir.path())).unwrap_err();
        assert!(why.contains("link"), "{why}");
        assert!(!dir.path().join("logs").exists());
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    /// The log is the first file the start writes. A link in its place would send the text
    /// into the settings.
    #[cfg(unix)]
    #[test]
    fn a_log_that_leads_into_the_data_refuses_the_start() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, "{}").unwrap();
        std::fs::create_dir(dir.path().join("logs")).unwrap();
        std::os::unix::fs::symlink("../config.json", dir.path().join("logs/desktop.log")).unwrap();
        let why = start_in(StartupOptions::new(dir.path())).unwrap_err();
        assert!(why.contains("desktop.log") && why.contains("link"), "{why}");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "{}");
    }

    /// The log is a second name of the settings. The refusal still reaches the user.
    #[test]
    fn a_log_with_a_second_name_refuses_the_start() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, "{}").unwrap();
        std::fs::create_dir(dir.path().join("logs")).unwrap();
        std::fs::hard_link(&config, dir.path().join("logs/desktop.log")).unwrap();
        let why = start_in(StartupOptions::new(dir.path())).unwrap_err();
        assert!(
            why.contains("desktop.log")
                && why.contains("hard link")
                && why.contains("Delete this log file"),
            "{why}"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "{}");
    }

    #[test]
    fn r2_set_language_installs_configs_in_disk_commit_order() {
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::TempDir::new().unwrap();
        let app = Arc::new(DesktopApp::new(
            test_engines().0,
            Arc::new(crate::events::NoopEventSink),
        ));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let (committed_tx, committed_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let first = {
            let app = Arc::clone(&app);
            std::thread::spawn(move || {
                AFTER_CONFIG_COMMIT.with(|h| {
                    *h.borrow_mut() = Some(Box::new(move || {
                        committed_tx.send(()).unwrap();
                        let _ = release_rx.recv_timeout(Duration::from_secs(10));
                    }));
                });
                app.set_language("fr", &[]).map(|_| ())
            })
        };
        committed_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first save reached disk");

        let (second_tx, second_rx) = mpsc::channel();
        {
            let app = Arc::clone(&app);
            std::thread::spawn(move || {
                second_tx
                    .send(app.set_language("de", &[]).map(|_| ()))
                    .unwrap();
            });
        }
        // The second save may finish only after the first one is installed.
        let early = second_rx.recv_timeout(Duration::from_millis(300)).ok();
        release_tx.send(()).unwrap();
        first.join().unwrap().unwrap();
        early
            .or_else(|| second_rx.recv_timeout(Duration::from_secs(5)).ok())
            .expect("second save finished")
            .unwrap();

        let (disk, _) = load_config(dir.path()).unwrap();
        assert_eq!(disk.language, "de");
        assert_eq!(
            live_config(&app).language,
            disk.language,
            "the live config must match the newest config on disk"
        );
    }

    /// A pairing that committed is reported, installed and its Leave delivered even when
    /// the remaining settings fail to save.
    #[test]
    fn r2_final_config_failure_after_publish_still_reports_the_committed_leave() {
        let dir = tempfile::TempDir::new().unwrap();
        let kc = FakeKeychain::default();
        let pairing = seed_follower(dir.path(), &kc);
        let backend = KeychainBackendAdapter(&kc);
        let mut values = BTreeMap::new();
        values.insert("upstreamUrl".to_owned(), String::new());
        values.insert("collectIntervalMinutes".to_owned(), "15".to_owned());
        let plan = PairingPlan::Publish {
            expected_revision: pairing.revision.clone(),
            server_url: String::new(),
            key: String::new(),
            worker: String::new(),
            left: true,
        };
        let saved = save_settings_locked_with(
            dir.path(),
            "en",
            &backend,
            &Ok(None),
            false,
            false,
            false,
            &values,
            &plan,
            write_file_atomic,
            |_path, _cfg| Err((false, "injected final config write failure".to_owned())),
        )
        .expect("the committed pairing is reported, not an error");

        assert!(
            saved.outcome.pairing_left,
            "the committed Leave must be delivered"
        );
        let err = saved.incomplete.expect("the settings failure is reported");
        assert!(err.contains("injected final config write failure"), "{err}");
        let (disk, _) = load_config(dir.path()).unwrap();
        assert_eq!(saved.cfg.pairing_revision, disk.pairing_revision);
        assert_eq!(saved.cfg.mode, "lead");
        assert_eq!(
            disk.collect_interval_minutes,
            saved.cfg.collect_interval_minutes
        );
        assert_eq!(
            saved.published_rev.as_deref(),
            Some(disk.pairing_revision.as_str())
        );
    }

    /// D8, Go `pairing.go:118-123`: a publication deletes the two shared pre-revision
    /// keychain accounts, but only once pairing.json reads back as the new revision. A
    /// failed pairing.json write, or a write that did not land, keeps them.
    #[tokio::test]
    async fn d8_publication_deletes_the_shared_legacy_accounts_only_once_pairing_json_lands() {
        use cashpilot_desktop_runtime::keychain::{ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER};
        let dir = tempfile::TempDir::new().unwrap();
        let (_engines, kc, _upstream) = test_engines();
        let pairing = seed_follower(dir.path(), &kc);
        for account in [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER] {
            kc.set(
                KEYRING_SERVICE,
                account,
                &Secret::new(format!("leg-{account}")),
            )
            .unwrap();
        }
        let legacy_left = || {
            [ACCOUNT_LEGACY_ENROL, ACCOUNT_LEGACY_WORKER]
                .iter()
                .filter(|a| kc.get(KEYRING_SERVICE, a).is_ok())
                .count()
        };
        let backend = KeychainBackendAdapter(kc.as_ref());
        type WritePairing<'w> = &'w dyn Fn(&Path, &[u8]) -> Result<(), String>;
        let publish = |write: WritePairing<'_>| {
            let mut cfg = load_config(dir.path()).unwrap().0;
            publish_pairing_locked_with(
                dir.path(),
                &backend,
                &Ok(None),
                false,
                &mut cfg,
                &pairing.revision,
                "",
                "",
                "",
                true,
                write,
            )
        };

        // A failed pairing.json write keeps them.
        let err =
            publish(&|_, _| Err("injected pairing.json write failure".to_owned())).unwrap_err();
        assert!(err.contains("injected pairing.json write failure"), "{err}");
        assert_eq!(
            legacy_left(),
            2,
            "a failed publication keeps the shared accounts"
        );

        // A write that reports success but leaves the old pairing.json keeps them too.
        publish(&|_, _| Ok(())).unwrap();
        assert_eq!(
            legacy_left(),
            2,
            "pairing.json does not read back as the new revision"
        );

        // Repair the marker that publication left, then publish for real.
        let mut cfg = load_config(dir.path()).unwrap().0;
        cfg.pairing_revision = pairing.revision.clone();
        cfg.upstream_url = pairing.server_url.clone();
        cfg.mode = "follower".to_owned();
        save_config(dir.path(), &cfg).unwrap();
        let rev = publish(&|path, bytes| write_file_atomic(path, bytes)).unwrap();
        let on_disk: Pairing =
            serde_json::from_slice(&std::fs::read(dir.path().join(PAIRING_FILE)).unwrap()).unwrap();
        assert_eq!(on_disk.revision, rev);
        assert_eq!(legacy_left(), 0, "Go deletes them on every publication");
    }

    /// When pairing.json and the config rollback both fail, the error names both, and the
    /// next save completes the Leave and delivers it instead of planning a no-op.
    #[tokio::test]
    async fn r2_failed_rollback_is_reported_and_the_next_save_completes_the_leave() {
        let dir = tempfile::TempDir::new().unwrap();
        let (engines, kc, upstream) = test_engines();
        let pairing = seed_follower(dir.path(), &kc);
        let backend = KeychainBackendAdapter(kc.as_ref());

        let mut cfg = load_config(dir.path()).unwrap().0;
        let config_path = dir.path().join(CONFIG_FILE);
        let err = publish_pairing_locked_with(
            dir.path(),
            &backend,
            &Ok(None),
            false,
            &mut cfg,
            &pairing.revision,
            "",
            "",
            "",
            true,
            |_path, _bytes| {
                // Make the rollback fail too: a folder now sits where config.json goes.
                std::fs::remove_file(&config_path).unwrap();
                std::fs::create_dir(&config_path).unwrap();
                std::fs::write(config_path.join("keep"), b"x").unwrap();
                Err("injected pairing.json write failure".to_owned())
            },
        )
        .unwrap_err();
        assert!(err.contains("injected pairing.json write failure"), "{err}");
        assert!(err.contains("restoring config.json also failed"), "{err}");

        // After the double failure the disk holds the Leave marker for the new revision
        // and the old pairing.json. Restore that marker where the test broke config.json.
        std::fs::remove_dir_all(&config_path).unwrap();
        let marker = DesktopConfig {
            mode: "lead".to_owned(),
            upstream_url: String::new(),
            pairing_revision: "rev-interrupted".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &marker).unwrap();

        let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();
        // Startup completed the publication.
        let p: Pairing =
            serde_json::from_slice(&std::fs::read(dir.path().join(PAIRING_FILE)).unwrap()).unwrap();
        assert_eq!(p.revision, "rev-interrupted");
        assert_eq!(p.server_url, "");
        assert!(
            crate::traits::Keychain::get(kc.as_ref(), KEYRING_SERVICE, ACCOUNT_PAIRING).is_err(),
            "the old follower credential is retired"
        );
        let _ = upstream;
    }

    /// NF-1: a headless Linux install keeps the new pairing credential only in its
    /// fallback file. Recovery of an interrupted key-only save must see it there and
    /// keep it, not delete it as a stale slot.
    #[test]
    fn r3_recovery_keeps_a_credential_held_only_in_the_fallback_file() {
        use cashpilot_desktop_runtime::keychain::KeychainError;
        struct NoSecretService;
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for NoSecretService {
            fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = DesktopConfig {
            mode: "lead".to_owned(),
            upstream_url: String::new(),
            pairing_revision: "rev-new".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &cfg).unwrap();
        // No pairing.json yet, so the new revision lives in the alternate slot.
        let (_, fallback) = pairing_slot(true);
        std::fs::write(
            dir.path().join(fallback),
            r#"{"revision":"rev-new","owner":""}"#,
        )
        .unwrap();

        let recovered =
            complete_interrupted_publication_locked(dir.path(), &NoSecretService, &Ok(None), false)
                .unwrap()
                .expect("the interrupted publication is completed");
        assert_eq!(recovered.revision, "rev-new");
        assert!(
            dir.path().join(fallback).exists(),
            "the saved credential in the fallback file must survive recovery"
        );
    }

    /// A Leave interrupted between the marker and pairing.json, found by the next save,
    /// is completed and its Leave reaches upstream.
    #[tokio::test]
    async fn r2_next_save_delivers_an_interrupted_leave() {
        let dir = tempfile::TempDir::new().unwrap();
        let (engines, kc, upstream) = test_engines();
        seed_follower(dir.path(), &kc);
        let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        // The marker of a Leave reached disk; pairing.json did not.
        let mut marker = load_config(dir.path()).unwrap().0;
        marker.upstream_url = String::new();
        marker.mode = "lead".to_owned();
        marker.pairing_revision = "rev-interrupted".to_owned();
        save_config(dir.path(), &marker).unwrap();

        let mut leave = BTreeMap::new();
        leave.insert("upstreamUrl".to_owned(), String::new());
        app.save_settings(&leave).await.unwrap();

        let calls = upstream.calls();
        assert!(
            calls.iter().any(|c| c.pairing_left),
            "the interrupted Leave must reach upstream: {calls:?}"
        );
        let p: Pairing =
            serde_json::from_slice(&std::fs::read(dir.path().join(PAIRING_FILE)).unwrap()).unwrap();
        assert_eq!(p.revision, "rev-interrupted");
        assert_eq!(live_config(&app).pairing_revision, "rev-interrupted");
        assert!(
            crate::traits::Keychain::get(kc.as_ref(), KEYRING_SERVICE, ACCOUNT_PAIRING).is_err()
        );
    }

    /// A first address-only publication that crashed before pairing.json is completed at
    /// startup instead of being refused as a Desktop 1.x install.
    #[test]
    fn r2_startup_completes_a_first_publication_cut_before_pairing_json() {
        let dir = tempfile::TempDir::new().unwrap();
        let (engines, kc, _) = test_engines();
        let backend = KeychainBackendAdapter(kc.as_ref());
        let mut cfg = DesktopConfig {
            mode: "lead".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &cfg).unwrap();
        // The crash: the marker and credential land, pairing.json never does, and the
        // process dies before any rollback: nothing after the pairing.json write runs.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            publish_pairing_locked_with(
                dir.path(),
                &backend,
                &Ok(None),
                false,
                &mut cfg,
                "",
                "https://hub.example.test:8443",
                "",
                "",
                false,
                |_path, _bytes| panic!("crash"),
            )
        }));
        let marker = DesktopConfig {
            mode: "follower".to_owned(),
            upstream_url: "https://hub.example.test:8443".to_owned(),
            pairing_revision: {
                let raw =
                    crate::traits::Keychain::get(kc.as_ref(), KEYRING_SERVICE, ACCOUNT_PAIRING_ALT)
                        .unwrap();
                serde_json::from_str::<PairingCredential>(raw.expose())
                    .unwrap()
                    .revision
            },
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &marker).unwrap();
        assert!(!dir.path().join(PAIRING_FILE).exists());

        let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path()))
            .expect("startup completes the publication instead of refusing");
        let (p, cred) = read_pairing(dir.path(), &backend).unwrap().unwrap();
        assert_eq!(p.revision, marker.pairing_revision);
        assert_eq!(p.server_url, marker.upstream_url);
        assert!(p.alternate);
        assert!(
            cred.is_some(),
            "the credential for the revision is readable"
        );
    }

    /// An older commit's effects never reach upstream after a newer commit's effects.
    #[tokio::test]
    async fn r2_an_older_leave_never_reaches_upstream_after_a_newer_save() {
        let dir = tempfile::TempDir::new().unwrap();
        let (engines, kc, upstream) = test_engines();
        seed_follower(dir.path(), &kc);
        let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *app.test_pause_before_effects.lock().unwrap() = Some((paused_tx, release_rx));

        let mut leave = BTreeMap::new();
        leave.insert("upstreamUrl".to_owned(), String::new());
        let mut newer = BTreeMap::new();
        newer.insert("collectIntervalMinutes".to_owned(), "15".to_owned());

        let first = app.save_settings(&leave);
        let second = async {
            paused_rx.await.unwrap();
            let res = app.save_settings(&newer).await;
            release_tx.send(()).unwrap();
            res
        };
        let (a, b) = tokio::join!(first, second);
        a.unwrap();
        b.unwrap();

        let calls = upstream.calls();
        assert!(!calls.is_empty());
        assert!(
            !calls.last().unwrap().pairing_left,
            "the older Leave arrived after the newer save: {calls:?}"
        );
    }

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
            &Ok(None),
            false,
            &mut cfg,
            "rev-old",
            "https://hub.example.test:8443",
            "",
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
        assert_eq!(restored.hub_note(), None);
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
            worker: String::new(),
            left: false,
        };

        let err = save_settings_locked_with(
            dir.path(),
            "en",
            &backend,
            &Ok(None),
            false,
            false,
            false,
            &values,
            &plan,
            |_path, _bytes| Err("injected pairing.json write failure".to_owned()),
            write_config_atomic_report_published,
        )
        .err()
        .expect("pairing write failure");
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

    // ---- r3: #1452 r2 review fixes -------------------------------------------------

    /// One OS account's shared keychain, as seen by several data folders. Reads of the
    /// accounts in `unreadable` fail as locked while writes still succeed, which the
    /// `Keychain` contract allows. Every mutation is recorded.
    #[derive(Default)]
    struct SharedSlots {
        entries: Mutex<BTreeMap<String, String>>,
        unreadable: Vec<&'static str>,
        mutations: Mutex<Vec<String>>,
    }

    impl SharedSlots {
        fn with(account: &str, value: &str) -> Self {
            let s = Self::default();
            s.put(account, value);
            s
        }
        fn put(&self, account: &str, value: &str) {
            self.entries
                .lock()
                .unwrap()
                .insert(account.to_owned(), value.to_owned());
        }
        fn entry(&self, account: &str) -> Option<String> {
            self.entries.lock().unwrap().get(account).cloned()
        }
        fn mutated(&self, prefix: &str) -> bool {
            self.mutations
                .lock()
                .unwrap()
                .iter()
                .any(|m| m.starts_with(prefix))
        }
    }

    impl cashpilot_desktop_runtime::keychain::KeychainBackend for SharedSlots {
        fn get(&self, _: &str, account: &str) -> Result<Secret, KeychainError> {
            if self.unreadable.contains(&account) {
                return Err(KeychainError::LockedOrDenied("locked".to_owned()));
            }
            self.entry(account)
                .map(Secret::new)
                .ok_or(KeychainError::NotFound)
        }
        fn set(&self, _: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            self.mutations
                .lock()
                .unwrap()
                .push(format!("set:{account}"));
            self.put(account, value.expose());
            Ok(())
        }
        fn delete(&self, _: &str, account: &str) -> Result<(), KeychainError> {
            self.mutations
                .lock()
                .unwrap()
                .push(format!("delete:{account}"));
            self.entries.lock().unwrap().remove(account);
            Ok(())
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    fn untagged_credential(revision: &str) -> String {
        serde_json::json!({ "revision": revision, "worker": "wk-x", "enrolment": "en-x" })
            .to_string()
    }

    fn seed_pairing(dir: &Path, revision: &str, server: &str, alternate: bool) -> DesktopConfig {
        let pairing = Pairing {
            revision: revision.to_owned(),
            server_url: server.to_owned(),
            suspended: false,
            alternate,
            firewall_program: String::new(),
            remove_firewall: false,
        };
        std::fs::write(
            dir.join(PAIRING_FILE),
            serde_json::to_vec_pretty(&pairing).unwrap(),
        )
        .unwrap();
        let cfg = DesktopConfig {
            mode: if server.is_empty() {
                "lead"
            } else {
                "follower"
            }
            .to_owned(),
            upstream_url: server.to_owned(),
            pairing_revision: revision.to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir, &cfg).unwrap();
        cfg
    }

    fn fresh_lead(dir: &Path) -> DesktopConfig {
        let cfg = DesktopConfig {
            mode: "lead".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir, &cfg).unwrap();
        cfg
    }

    /// Two data folders share one OS account. Folder B's live pairing sits untagged in
    /// the primary slot (written by Go). Folder A's first publication goes to the
    /// alternate slot and retires the primary one, which A cannot prove is its own: the
    /// entry stays.
    #[test]
    fn r3_first_publication_keeps_another_folders_untagged_credential() {
        let folder_b = untagged_credential("rev-folder-b");
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &folder_b);
        let dir_a = tempfile::TempDir::new().unwrap();
        let mut cfg = fresh_lead(dir_a.path());
        publish_pairing_locked_with(
            dir_a.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "https://hub.example.test:8443",
            "",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING).as_deref(),
            Some(folder_b.as_str())
        );
        assert!(!kc.mutated(&format!("delete:{ACCOUNT_PAIRING}")));
        assert!(kc.entry(ACCOUNT_PAIRING_ALT).is_some());
    }

    /// Run `first` on this thread with a pause after its shared-slot read. During the
    /// pause `second` starts on another thread; the pause ends when `second` returns,
    /// or after 500 ms when `second` is waiting for the account lock that `first` holds.
    fn interleave_after_shared_read<A, B: Send>(
        first: impl FnOnce() -> A,
        second: impl FnOnce() -> B + Send,
    ) -> (A, B) {
        let (start_tx, start_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let other = scope.spawn(move || {
                start_rx.recv().unwrap();
                let res = second();
                let _ = done_tx.send(());
                res
            });
            AFTER_SHARED_SLOT_READ.with(|h| {
                *h.borrow_mut() = Some(Box::new(move || {
                    start_tx.send(()).unwrap();
                    let _ = done_rx.recv_timeout(std::time::Duration::from_millis(500));
                }));
            });
            let a = first();
            AFTER_SHARED_SLOT_READ.with(|h| h.borrow_mut().take());
            (a, other.join().unwrap())
        })
    }

    /// A backend that runs the shared-slot read hook after each master-key read.
    struct PauseAfterMasterKeyRead<'a>(&'a SharedSlots);

    impl cashpilot_desktop_runtime::keychain::KeychainBackend for PauseAfterMasterKeyRead<'_> {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            let res = self.0.get(service, account);
            if account == cashpilot_desktop_runtime::keychain::ACCOUNT_MASTER_KEY {
                run_after_shared_slot_read_hook();
            }
            res
        }
        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            self.0.set(service, account, value)
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            self.0.delete(service, account)
        }
        fn is_always_present(&self) -> bool {
            self.0.is_always_present()
        }
    }

    /// Two empty data folders start at once. Folder A reads no master key, then folder
    /// B starts. Under the account lock B waits and reads the key A minted; without it
    /// both mint, and the shared entry keeps only one of the two keys.
    #[test]
    fn r6_two_folders_starting_together_share_one_master_key() {
        let kc = SharedSlots::default();
        let backend = PauseAfterMasterKeyRead(&kc);
        let lock_dir = tempfile::TempDir::new().unwrap();
        let lock: KeychainLockPath = Ok(Some(lock_dir.path().join("keychain.lock")));
        let dir_a = tempfile::TempDir::new().unwrap();
        let dir_b = tempfile::TempDir::new().unwrap();
        let (a, b) = interleave_after_shared_read(
            || resolve_startup_master_key(&backend, &lock, dir_a.path(), None, true).unwrap(),
            || resolve_startup_master_key(&backend, &lock, dir_b.path(), None, true).unwrap(),
        );
        assert!(
            a.0.key == b.0.key,
            "the two folders minted different master keys"
        );
    }

    /// Two data folders publish their first pairing into the same shared slot at once.
    /// Folder A reads the slot as empty, then folder B runs its whole publication before
    /// A writes. Under the account lock B waits, finds A's entry and refuses. Without it
    /// B commits, A overwrites B's credential, and B's committed pairing has no key.
    #[test]
    fn r4_two_folders_never_lose_a_committed_pairing_credential() {
        let kc = SharedSlots::default();
        let lock_dir = tempfile::TempDir::new().unwrap();
        let lock: KeychainLockPath = Ok(Some(lock_dir.path().join("keychain.lock")));
        let dir_a = tempfile::TempDir::new().unwrap();
        let dir_b = tempfile::TempDir::new().unwrap();
        let mut cfg_a = fresh_lead(dir_a.path());
        let mut cfg_b = fresh_lead(dir_b.path());
        let publish = |dir: &Path, cfg: &mut DesktopConfig, server: &str| {
            publish_pairing_locked_with(
                dir,
                &kc,
                &lock,
                false,
                cfg,
                "",
                server,
                "",
                "",
                false,
                write_file_atomic,
            )
        };
        let (res_a, res_b) = interleave_after_shared_read(
            || publish(dir_a.path(), &mut cfg_a, "https://a.example.test:8443"),
            || publish(dir_b.path(), &mut cfg_b, "https://b.example.test:8443"),
        );

        // Every pairing that reached disk still reads its own credential.
        for (name, dir) in [("A", dir_a.path()), ("B", dir_b.path())] {
            if let Some((p, cred)) = read_pairing(dir, &kc).unwrap() {
                assert_eq!(
                    cred.map(|c| c.revision),
                    Some(p.revision),
                    "folder {name} committed a pairing whose credential is gone"
                );
            }
        }
        res_a.expect("folder A, which read first, publishes");
        let err = res_b.expect_err("folder B must not take folder A's slot");
        assert!(err.contains("not proven"), "{err}");
        assert!(!dir_b.path().join(PAIRING_FILE).exists());
    }

    /// Two data folders start at once and both find no fleet key. Under the account
    /// lock the second reads the key the first minted, so both use the stored key.
    #[test]
    fn r4_two_folders_starting_together_share_one_fleet_key() {
        let kc = SharedSlots::default();
        let lock_dir = tempfile::TempDir::new().unwrap();
        let lock: KeychainLockPath = Ok(Some(lock_dir.path().join("keychain.lock")));
        let dir_a = tempfile::TempDir::new().unwrap();
        let dir_b = tempfile::TempDir::new().unwrap();
        let (key_a, key_b) = interleave_after_shared_read(
            || ensure_fleet_api_key(&kc, &lock, dir_a.path()).unwrap(),
            || ensure_fleet_api_key(&kc, &lock, dir_b.path()).unwrap(),
        );
        let stored = kc.entry(ACCOUNT_FLEET_KEY).unwrap();
        assert_eq!(key_a, stored, "folder A uses a key that is not stored");
        assert_eq!(key_b, stored, "folder B uses a key that is not stored");
    }

    /// A transient read failure on an optional backend (Linux Secret Service) never
    /// replaces another data folder's pairing credential: the publication goes to the
    /// folder's own fallback file, and both folders read their own credential back.
    #[test]
    fn r5_transient_read_error_never_replaces_another_folders_pairing() {
        let kc = FakeKeychain::new(false);
        let backend = KeychainBackendAdapter(&kc);
        let dir_a = tempfile::TempDir::new().unwrap();
        let dir_b = tempfile::TempDir::new().unwrap();
        let mut cfg_a = fresh_lead(dir_a.path());
        let mut cfg_b = fresh_lead(dir_b.path());
        let publish = |dir: &Path, cfg: &mut DesktopConfig, server: &str, worker: &str| {
            publish_pairing_locked_with(
                dir,
                &backend,
                &Ok(None),
                false,
                cfg,
                "",
                server,
                "",
                worker,
                false,
                write_file_atomic,
            )
        };
        let rev_a = publish(
            dir_a.path(),
            &mut cfg_a,
            "https://a.example.test:8443",
            "wk-a",
        )
        .unwrap();
        kc.set_get_error(Some(crate::traits::KeychainError::Unavailable(
            "Secret Service timed out".to_owned(),
        )));
        let rev_b = publish(
            dir_b.path(),
            &mut cfg_b,
            "https://b.example.test:8443",
            "wk-b",
        )
        .unwrap();
        kc.set_get_error(None);

        let (p_a, cred_a) = read_pairing(dir_a.path(), &backend).unwrap().unwrap();
        let cred_a = cred_a.expect("folder A's credential survives B's publication");
        assert_eq!(
            (p_a.revision.as_str(), cred_a.worker.as_str()),
            (rev_a.as_str(), "wk-a")
        );
        let (p_b, cred_b) = read_pairing(dir_b.path(), &backend).unwrap().unwrap();
        let cred_b = cred_b.expect("folder B reads its own fallback credential");
        assert_eq!(
            (p_b.revision.as_str(), cred_b.worker.as_str()),
            (rev_b.as_str(), "wk-b")
        );
    }

    /// A transient read failure on an optional backend never replaces the stored fleet
    /// key: the second folder keeps its new key in its own fallback file.
    #[test]
    fn r5_transient_read_error_never_replaces_the_fleet_key() {
        let kc = FakeKeychain::new(false);
        let backend = KeychainBackendAdapter(&kc);
        let dir_a = tempfile::TempDir::new().unwrap();
        let dir_b = tempfile::TempDir::new().unwrap();
        let key_a = ensure_fleet_api_key(&backend, &Ok(None), dir_a.path()).unwrap();
        kc.set_get_error(Some(crate::traits::KeychainError::Unavailable(
            "Secret Service timed out".to_owned(),
        )));
        let key_b = ensure_fleet_api_key(&backend, &Ok(None), dir_b.path()).unwrap();
        kc.set_get_error(None);
        assert_eq!(
            ensure_fleet_api_key(&backend, &Ok(None), dir_a.path()).unwrap(),
            key_a,
            "folder A's fleet key was replaced"
        );
        assert_ne!(key_a, key_b);
        assert!(dir_b.path().join(FALLBACK_FLEET_KEY).exists());
    }

    /// Two processes of one OS account share the account keychain lock even when their
    /// home and app-data variables differ. The test holds the real account lock and
    /// runs itself again in a child process whose `HOME`, `USERPROFILE`, `APPDATA`,
    /// `LOCALAPPDATA` and XDG folders point at another folder. The child must resolve
    /// the same file and find it locked.
    #[test]
    fn r5_account_lock_ignores_home_overrides() {
        const PROBE: &str = "CASHPILOT_TEST_ACCOUNT_LOCK_PROBE";
        if let Some(out) = std::env::var_os(PROBE) {
            let path = crate::traits::account_keychain_lock_path().unwrap();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&path)
                .unwrap();
            let busy = matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock));
            std::fs::write(out, format!("{}\n{busy}", path.display())).unwrap();
            return;
        }

        let path = crate::traits::account_keychain_lock_path().unwrap();
        let guard = lock_account_keychain(&Ok(Some(path.clone()))).unwrap();
        let other = tempfile::TempDir::new().unwrap();
        let out = other.path().join("probe.txt");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "app::tests::r5_account_lock_ignores_home_overrides",
                "--test-threads=1",
            ])
            .env(PROBE, &out)
            .env("HOME", other.path())
            .env("USERPROFILE", other.path())
            .env("APPDATA", other.path())
            .env("LOCALAPPDATA", other.path())
            .env("XDG_CONFIG_HOME", other.path())
            .env("XDG_DATA_HOME", other.path())
            .status()
            .unwrap();
        drop(guard);
        assert!(status.success(), "the probe process failed: {status}");
        let report = std::fs::read_to_string(&out).unwrap();
        let (child_path, busy) = report.split_once('\n').unwrap();
        assert_eq!(
            child_path,
            path.display().to_string(),
            "a process with another HOME resolves another lock file"
        );
        assert_eq!(
            busy, "true",
            "the other process did not wait for the held lock"
        );
    }

    /// A shared keychain whose lock cannot be located is never changed.
    #[test]
    fn r4_unlocatable_account_lock_refuses_shared_mutation() {
        let kc = SharedSlots::default();
        let lock: KeychainLockPath = Err("no home folder".to_owned());
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = fresh_lead(dir.path());
        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &lock,
            false,
            &mut cfg,
            "",
            "https://hub.example.test:8443",
            "",
            "",
            false,
            write_file_atomic,
        )
        .unwrap_err();
        assert!(err.contains("cannot lock the keychain entries"), "{err}");
        assert!(ensure_fleet_api_key(&kc, &lock, dir.path()).is_err());
        assert!(!kc.mutated("set:") && !kc.mutated("delete:"));
        assert!(!dir.path().join(PAIRING_FILE).exists());
    }

    /// A publication never replaces an entry it cannot prove is this folder's.
    #[test]
    fn r3_publication_refuses_an_entry_it_cannot_prove() {
        let other = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-unknown",
            worker: "wk-other",
            enrolment: "",
            owner: "other-client@/other/data/folder",
        })
        .unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &other);
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = fresh_lead(dir.path());
        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "https://hub.example.test:8443",
            "",
            "",
            false,
            write_file_atomic,
        )
        .unwrap_err();
        assert!(err.contains("not proven"), "{err}");
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT).as_deref(),
            Some(other.as_str())
        );
        assert!(!kc.mutated("set:"));
        assert!(!dir.path().join(PAIRING_FILE).exists());
    }

    /// An entry that cannot be read is never replaced or deleted, even though the
    /// backend would let the mutation through.
    #[test]
    fn r3_unreadable_slot_is_never_mutated() {
        // Publication into an unreadable slot.
        let kc = SharedSlots {
            unreadable: vec![ACCOUNT_PAIRING_ALT],
            ..SharedSlots::default()
        };
        kc.put(ACCOUNT_PAIRING_ALT, &untagged_credential("rev-other"));
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = fresh_lead(dir.path());
        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "https://hub.example.test:8443",
            "",
            "",
            false,
            write_file_atomic,
        )
        .unwrap_err();
        assert!(err.contains("cannot be read"), "{err}");
        assert!(!kc.mutated("set:"));

        // Retirement of an unreadable previous slot.
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", true);
        publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .unwrap();
        assert!(!kc.mutated(&format!("delete:{ACCOUNT_PAIRING_ALT}")));
    }

    /// Recovery keeps this folder's fallback credential for the recovered revision,
    /// even when the shared entry for that slot holds an older generation.
    #[test]
    fn r3_recovery_keeps_a_fallback_credential_shadowed_by_an_older_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let marker = DesktopConfig {
            mode: "lead".to_owned(),
            pairing_revision: "rev-new".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &marker).unwrap();
        let fallback = dir.path().join(FALLBACK_PAIRING_ALT);
        std::fs::write(&fallback, untagged_credential("rev-new")).unwrap();
        let older = untagged_credential("rev-old");
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &older);

        complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .unwrap()
            .expect("the publication is completed");
        assert!(
            fallback.exists(),
            "the matching fallback credential was deleted"
        );
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT).as_deref(),
            Some(older.as_str())
        );
    }

    /// A damaged shared entry does not hide the committed credential in this folder's
    /// fallback file; with no matching fallback the parse error stays.
    #[test]
    fn r6_read_pairing_uses_the_fallback_behind_a_damaged_shared_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(dir.path(), "rev-2", "https://hub.example.test:8443", false);
        let kc = SharedSlots::with(ACCOUNT_PAIRING, "{not json");
        let err = read_pairing(dir.path(), &kc).unwrap_err();
        assert!(err.contains("invalid pairing credential JSON"), "{err}");
        std::fs::write(
            dir.path().join(FALLBACK_PAIRING),
            untagged_credential("rev-1"),
        )
        .unwrap();
        assert!(
            read_pairing(dir.path(), &kc).is_err(),
            "a stale fallback was used"
        );
        std::fs::write(
            dir.path().join(FALLBACK_PAIRING),
            untagged_credential("rev-2"),
        )
        .unwrap();
        let (_, cred) = read_pairing(dir.path(), &kc).unwrap().unwrap();
        assert_eq!(cred.expect("credential found").revision, "rev-2");
        assert_eq!(kc.entry(ACCOUNT_PAIRING).as_deref(), Some("{not json"));
    }

    /// The reader takes the credential whose revision matches, from either store.
    #[test]
    fn r3_read_pairing_finds_the_fallback_credential_behind_an_older_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(dir.path(), "rev-2", "https://hub.example.test:8443", false);
        std::fs::write(
            dir.path().join(FALLBACK_PAIRING),
            untagged_credential("rev-2"),
        )
        .unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &untagged_credential("rev-1"));
        let (_, cred) = read_pairing(dir.path(), &kc).unwrap().unwrap();
        assert_eq!(cred.expect("credential found").revision, "rev-2");
    }

    /// Clearing the key for the same server must not publish a revision without the
    /// worker when the current credential could not be read.
    #[test]
    fn r3_key_clear_after_a_credential_read_error_is_refused() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let kc = SharedSlots {
            unreadable: vec![ACCOUNT_PAIRING],
            ..SharedSlots::default()
        };
        let plan = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true);
        assert!(
            plan.is_err(),
            "a publication without the worker was planned"
        );
    }

    /// Clearing the key for the same server on Linux, with Secret Service down and no
    /// fallback file, must not publish a revision without the worker: the reader saw
    /// "no credential", which is not a confirmed absence. A readable store still plans
    /// the publication, and a Leave does not depend on the read.
    #[test]
    fn r6_key_clear_with_secret_service_unavailable_keeps_the_worker() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let kc = FakeKeychain::new(false);
        let backend = KeychainBackendAdapter(&kc);
        kc.set_get_error(Some(crate::traits::KeychainError::Unavailable(
            "Secret Service timed out".to_owned(),
        )));
        let plan = plan_settings_pairing("en", dir.path(), &backend, &cfg, "", false, "", true);
        assert!(
            plan.is_err(),
            "a publication without the worker was planned while the store was unavailable"
        );
        let leave = plan_settings_pairing("en", dir.path(), &backend, &cfg, "", true, "", true);
        assert!(
            matches!(leave, Ok(PairingPlan::Publish { left: true, .. })),
            "Leave must not depend on the credential read"
        );
        kc.set_get_error(None);
        let plan = plan_settings_pairing("en", dir.path(), &backend, &cfg, "", false, "", true);
        assert!(
            matches!(plan, Ok(PairingPlan::Publish { left: false, .. })),
            "a confirmed absence still plans the publication"
        );
    }

    /// If the optional keychain is unavailable during `read_pairing` and recovers by
    /// the follow-up `backend.get`, the matching credential must be recovered rather
    /// than discarded (which would publish an empty worker). Leave stays independent.
    #[test]
    fn r7_store_recovering_between_reads_preserves_worker() {
        struct RecoverOnSecondRead {
            calls: std::sync::atomic::AtomicUsize,
            payload: String,
        }
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for RecoverOnSecondRead {
            fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(KeychainError::Unavailable(
                        "Secret Service timed out".to_owned(),
                    ))
                } else {
                    Ok(Secret::new(self.payload.clone()))
                }
            }
            fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
                Ok(())
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Ok(())
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let payload = serde_json::json!({
            "revision": "rev-1",
            "worker": "wk-live",
            "enrolment": "en-old",
        })
        .to_string();

        let backend = RecoverOnSecondRead {
            calls: std::sync::atomic::AtomicUsize::new(0),
            payload: payload.clone(),
        };
        let plan = plan_settings_pairing("en", dir.path(), &backend, &cfg, "", false, "", true)
            .expect("clearing the key after store recovery should plan a publication");
        match plan {
            PairingPlan::Publish {
                worker,
                left: false,
                ..
            } => {
                assert_eq!(
                    worker, "wk-live",
                    "recovered credential worker was discarded between reads"
                );
            }
            _ => panic!("expected Publish preserving worker"),
        }

        let leave_backend = RecoverOnSecondRead {
            calls: std::sync::atomic::AtomicUsize::new(0),
            payload,
        };
        let leave =
            plan_settings_pairing("en", dir.path(), &leave_backend, &cfg, "", true, "", true);
        assert!(
            matches!(leave, Ok(PairingPlan::Publish { left: true, ref worker, .. }) if worker.is_empty()),
            "Leave must stay independent of the credential read"
        );
    }

    /// A credential the fallback reader could not read back is refused before any write.
    #[test]
    fn r3_oversized_credential_is_refused_before_any_write() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = fresh_lead(dir.path());
        let kc = SharedSlots::default();
        let key = "k".repeat(PAIRING_CREDENTIAL_LIMIT + 1);
        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "",
            &key,
            "",
            false,
            write_file_atomic,
        )
        .unwrap_err();
        assert!(err.contains("too long"), "{err}");
        assert!(!kc.mutated("set:"));
        let (on_disk, _) = load_config(dir.path()).unwrap();
        assert!(on_disk.pairing_revision.is_empty());
    }

    fn engines_with(
        fence: Arc<crate::traits::FakeLanFence>,
        firewall: Arc<crate::traits::FakeFirewall>,
    ) -> Engines {
        let (mut engines, _, _) = test_engines();
        engines.lan_fence = fence;
        engines.firewall = firewall;
        engines
    }

    /// A change of what may run, or of the LAN fence, is still carried out when a newer,
    /// unrelated save overtakes its effects. One that changes neither asks for nothing.
    #[tokio::test]
    async fn r3_an_overtaken_change_is_still_carried_out() {
        let dir = tempfile::TempDir::new().unwrap();
        let app = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *app.test_pause_before_effects.lock().unwrap() = Some((paused_tx, release_rx));

        let mut isolation = BTreeMap::new();
        isolation.insert("isolation".to_owned(), "on".to_owned());
        isolation.insert("proxiedOnly".to_owned(), "true".to_owned());
        let mut newer = BTreeMap::new();
        newer.insert("collectIntervalMinutes".to_owned(), "15".to_owned());

        let first = app.save_settings(&isolation);
        let second = async {
            paused_rx.await.unwrap();
            let res = app.save_settings(&newer).await;
            release_tx.send(()).unwrap();
            res
        };
        let (a, b) = tokio::join!(first, second);
        a.unwrap();
        b.unwrap();
        let due = async || {
            let now = std::time::Duration::ZERO;
            let hold = tokio::time::timeout(now, app.due().hold.notified()).await;
            let fence = tokio::time::timeout(now, app.due().fence.notified()).await;
            (hold.is_ok(), fence.is_ok())
        };
        assert_eq!(due().await, (true, true));
        app.save_settings(&newer).await.unwrap();
        assert_eq!(due().await, (false, false));
    }

    /// A panicking shutdown hook does not skip the other hooks, and shutdown settles
    /// with an error instead of unwinding.
    #[test]
    fn r3_a_panicking_shutdown_hook_still_settles_shutdown() {
        let dir = tempfile::TempDir::new().unwrap();
        let app = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();
        let ran = Arc::new(AtomicBool::new(false));
        app.register_shutdown_hook(|| panic!("hook failure"));
        {
            let ran = Arc::clone(&ran);
            app.register_shutdown_hook(move || ran.store(true, Ordering::SeqCst));
        }
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.shutdown()))
            .expect("shutdown must not unwind");
        assert!(res.is_err());
        assert!(ran.load(Ordering::SeqCst), "the later hook was skipped");
        assert_eq!(app.shutdown(), res, "later callers get the settled result");
    }

    /// A step that runs when the app closes hears of it, and still records how it ended. No other
    /// one begins.
    #[test]
    fn a_shutdown_waits_for_a_step_that_records_its_end() {
        let dir = tempfile::TempDir::new().unwrap();
        let app = Arc::new(DesktopApp::new(
            test_engines().0,
            Arc::new(crate::events::NoopEventSink),
        ));
        app.startup(StartupOptions::new(dir.path())).unwrap();
        let work = app.running().begin().unwrap();
        let step = {
            let (app, cancel) = (Arc::clone(&app), app.cancellation_token());
            std::thread::spawn(move || {
                let _work = work;
                while !cancel.is_cancelled() {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                // Longer than a shutdown without a step takes.
                std::thread::sleep(std::time::Duration::from_millis(500));
                assert!(app.running().begin().is_err());
                app.with_store_mut(|_| ())
            })
        };
        app.shutdown().unwrap();
        assert_eq!(step.join().unwrap(), Ok(()));
    }

    /// Go applyLanguage sets the process language at startup and on every change
    /// (i18n_app.go:64), so backend text such as the GPU hints follows the window.
    #[test]
    fn set_language_updates_process_locale_for_backend_messages() {
        let dir = tempfile::TempDir::new().unwrap();
        let app = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        crate::i18n::set_current("fr");
        app.startup(StartupOptions::new(dir.path())).unwrap();
        assert_eq!(
            crate::i18n::current(),
            "en",
            "startup sets the active language"
        );
        app.set_language("es", &[]).unwrap();
        assert_eq!(crate::i18n::current(), "es");
        let key = "go.runtime.gpu.reason.wsl";
        assert_ne!(
            crate::i18n::t(&crate::i18n::current(), key, &[]),
            crate::i18n::t("en", key, &[])
        );
        crate::i18n::set_current("de");
        app.get_language_state(&[]).unwrap();
        assert_eq!(
            crate::i18n::current(),
            "es",
            "the language state reapplies it"
        );
    }

    /// A language change that waited on the config lock while shutdown finished is
    /// refused before it writes.
    #[test]
    fn r3_a_commit_waiting_on_the_lock_is_refused_after_shutdown() {
        let dir = tempfile::TempDir::new().unwrap();
        let app = Arc::new(DesktopApp::new(
            test_engines().0,
            Arc::new(crate::events::NoopEventSink),
        ));
        app.startup(StartupOptions::new(dir.path())).unwrap();
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dir.path().join(CONFIG_LOCK_FILE))
            .unwrap();
        lock.lock().unwrap();
        let waiting = {
            let app = Arc::clone(&app);
            std::thread::spawn(move || app.set_language("es", &[]))
        };
        std::thread::sleep(std::time::Duration::from_millis(300));
        app.shutdown().unwrap();
        lock.unlock().unwrap();
        let res = waiting.join().unwrap();
        assert!(res.is_err());
        let (on_disk, _) = load_config(dir.path()).unwrap();
        assert_ne!(on_disk.language, "es", "the refused change reached disk");
    }

    /// Start options for a folder that this version already works with: it has an identity.
    fn start_current(dir: impl AsRef<Path>) -> StartupOptions {
        let _ = ClientIdentity::load_or_init(dir.as_ref(), None);
        StartupOptions::new(dir.as_ref())
    }

    /// A Leave that startup completes reaches the firewall, like a Leave saved live.
    #[tokio::test]
    async fn r3_startup_delivers_a_recovered_leave_to_the_firewall() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir.path(),
            "rev-joined",
            "https://hub.example.test:8443",
            false,
        );
        // The Leave's marker reached disk; pairing.json still names the joined revision.
        let marker = DesktopConfig {
            mode: "lead".to_owned(),
            pairing_revision: "rev-left".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &marker).unwrap();
        let firewall = Arc::new(crate::traits::FakeFirewall::new(true));
        let engines = engines_with(
            Arc::new(crate::traits::FakeLanFence::default()),
            Arc::clone(&firewall),
        );
        let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        app.startup(start_current(dir.path())).unwrap();
        app.deliver_startup_effects().await;
        let calls = firewall.calls();
        assert!(
            calls
                .iter()
                .any(|c| c == "remove_rule:CashPilot.Desktop.ServerCommands:rev=rev-left"),
            "{calls:?}"
        );
    }

    /// The notice about an old key is consumed by the start that finds it. It is said once, and
    /// the removal of the firewall rule waits for who can answer its question.
    #[tokio::test]
    async fn the_startup_notice_is_said_without_the_other_effects() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut opts = start_current(dir.path());
        opts.other_accounts = |_| None;
        seed_pairing(dir.path(), "rev-left", "", true);
        write_firewall_retire_marker(dir.path(), "rev-left", SERVER_COMMANDS_FIREWALL_RULE_ID)
            .unwrap();
        write_owned_retire_markers(
            dir.path(),
            &[PendingOwnedRetire {
                account: ACCOUNT_PAIRING.to_owned(),
                fallback: FALLBACK_PAIRING.to_owned(),
                revision: "rev-go".to_owned(),
                owner: pairing_owner_id(dir.path()),
                check_legacy_notice: true,
            }],
        )
        .unwrap();
        let untagged = r#"{"revision":"rev-go","worker":"wk-go","enrolment":""}"#;
        let kc = Arc::new(FakeKeychain::default());
        crate::traits::Keychain::set(
            kc.as_ref(),
            KEYRING_SERVICE,
            ACCOUNT_PAIRING,
            &Secret::new(untagged.to_owned()),
        )
        .unwrap();
        let firewall = Arc::new(crate::traits::FakeFirewall::new(true));
        let mut engines = engines_with(
            Arc::new(crate::traits::FakeLanFence::default()),
            Arc::clone(&firewall),
        );
        engines.keychain = kc;
        let events = Arc::new(crate::events::RecordingEventSink::default());
        let app = DesktopApp::new(engines, Arc::clone(&events) as _);
        app.startup(opts).unwrap();
        let said = || {
            let all = events.events();
            let old_key = |e: &&AppEvent| matches!(e, AppEvent::Notice { scope, message } if scope == "pairing" && message.contains(ACCOUNT_PAIRING));
            all.iter().filter(old_key).count()
        };
        app.say_startup_notice();
        assert_eq!(said(), 1);
        assert_eq!(firewall.calls(), Vec::<String>::new());
        assert!(read_firewall_retire_marker(dir.path()).unwrap().is_some());

        app.say_startup_notice();
        app.deliver_startup_effects().await;
        assert_eq!(said(), 1);
        assert_eq!(firewall.calls().len(), 1);
    }

    /// A start whose account keychain lock fails leaves an interrupted Leave pending.
    /// The next start completes it, retires the old credential and delivers the Leave.
    #[tokio::test]
    async fn r5_failed_account_lock_keeps_an_interrupted_leave_for_the_next_start() {
        use crate::traits::Keychain;
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir.path(),
            "rev-joined",
            "https://hub.example.test:8443",
            false,
        );
        let marker = DesktopConfig {
            mode: "lead".to_owned(),
            pairing_revision: "rev-left".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &marker).unwrap();
        let owner = pairing_owner_id(dir.path());
        let owned_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-joined",
            worker: "wk-joined",
            enrolment: "",
            owner: &owner,
        })
        .unwrap();
        let kc = Arc::new(FakeKeychain::default());
        kc.set(KEYRING_SERVICE, ACCOUNT_PAIRING, &Secret::new(owned_cred))
            .unwrap();
        // A regular file where the lock folder should be: the lock cannot be created.
        let locks = tempfile::TempDir::new().unwrap();
        std::fs::write(locks.path().join("not-a-folder"), b"").unwrap();
        kc.set_account_lock_path(Some(locks.path().join("not-a-folder").join("k.lock")));
        let firewall = Arc::new(crate::traits::FakeFirewall::new(true));
        let mut engines = engines_with(
            Arc::new(crate::traits::FakeLanFence::default()),
            Arc::clone(&firewall),
        );
        engines.keychain = Arc::clone(&kc) as Arc<dyn Keychain>;

        let first = DesktopApp::new(engines.clone(), Arc::new(crate::events::NoopEventSink));
        assert!(first.startup(StartupOptions::new(dir.path())).is_err());
        let pending = read_pairing_file(dir.path()).unwrap().unwrap();
        assert_eq!(pending.revision, "rev-joined", "the Leave is still pending");

        kc.set_account_lock_path(Some(locks.path().join("k.lock")));
        let next = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        next.startup(StartupOptions::new(dir.path())).unwrap();
        next.deliver_startup_effects().await;
        let calls = firewall.calls();
        assert!(
            calls
                .iter()
                .any(|c| c == "remove_rule:CashPilot.Desktop.ServerCommands:rev=rev-left"),
            "the next start delivers the Leave: {calls:?}"
        );
        assert!(
            matches!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING),
                Err(crate::traits::KeychainError::NotFound)
            ),
            "the next start retires the old credential"
        );
    }

    /// A first join stopped after its marker with no proof, in a folder with no 1.x
    /// files: the shared 1.x keychain account another folder left behind is no carry-over
    /// evidence, so config.json goes back to its exact earlier bytes and the start runs.
    /// Only an untagged credential staged for the marker's revision (what a Go 2.x
    /// carry-over stages before its marker, Go `pairing.go:97-106`) ties that account to
    /// the publication: then only the marker goes and the 1.x folder is refused.
    #[test]
    fn interrupted_first_join_ignores_another_folders_legacy_keychain() {
        use crate::traits::Keychain;
        const NEW: &str = "https://new-hub.example.test:8443";
        let start = |dir: &Path, staged: Option<String>| {
            let kc = Arc::new(FakeKeychain::default());
            kc.set(
                KEYRING_SERVICE,
                cashpilot_desktop_runtime::keychain::ACCOUNT_LEGACY_ENROL,
                &Secret::new(["legacy", "enrol", "value"].join("-")),
            )
            .unwrap();
            if let Some(raw) = staged {
                kc.set(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT, &Secret::new(raw))
                    .unwrap();
            }
            let mut engines = engines_with(
                Arc::new(crate::traits::FakeLanFence::default()),
                Arc::new(crate::traits::FakeFirewall::new(true)),
            );
            engines.keychain = Arc::clone(&kc) as Arc<dyn Keychain>;
            let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
            app.startup(StartupOptions::new(dir)).map(|_| ())
        };
        // config.json as it was before the join (`before`), then marked for it.
        let stopped_first_join = |base: DesktopConfig| {
            let dir = tempfile::TempDir::new().unwrap();
            write_config_atomic(dir.path(), &base).unwrap();
            let before = std::fs::read(dir.path().join(CONFIG_FILE)).unwrap();
            let _ = pairing_owner_id(dir.path());
            let (mut cfg, _) = load_config(dir.path()).unwrap();
            cfg.pairing_revision = "rev-first".to_owned();
            cfg.upstream_url = NEW.to_owned();
            cfg.mode = "follower".to_owned();
            write_config_atomic(dir.path(), &cfg).unwrap();
            (dir, before)
        };

        // Another folder's leftover: a clean rollback, on this start and the next.
        let (dir, before) = stopped_first_join(DesktopConfig {
            mode: "lead".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        });
        for _ in 0..2 {
            start(dir.path(), None).unwrap();
            assert_eq!(std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
            assert!(read_pairing_file(dir.path()).unwrap().is_none());
        }

        // A malformed record for the marker's revision is not Go's: Go writes `worker`
        // and `enrolment` as strings (`pairing.go:26-30`). The same clean rollback.
        for malformed in [
            r#"{"revision":"rev-first","worker":{},"enrolment":""}"#,
            r#"{"revision":"rev-first","worker":"","enrolment":5}"#,
            r#"{"revision":"rev-first","worker":null,"enrolment":""}"#,
        ] {
            let (dir, before) = stopped_first_join(DesktopConfig {
                mode: "lead".to_owned(),
                first_run_complete: true,
                ..DesktopConfig::default()
            });
            for attempt in 0..2 {
                if let Err(err) = start(dir.path(), Some(malformed.to_owned())) {
                    panic!("{malformed}: start {attempt} must run: {err}");
                }
                assert_eq!(
                    std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
                    before,
                    "{malformed}: start {attempt}"
                );
                assert!(read_pairing_file(dir.path()).unwrap().is_none());
            }
        }

        // A Go 2.x carry-over: its untagged staged credential for the marker's revision
        // keeps the 1.x server and mode, and the 1.x folder is refused.
        let (dir, before) = stopped_first_join(DesktopConfig {
            mode: "follower".to_owned(),
            upstream_url: NEW.to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        });
        // Go's bytes (`pairing.go:297-305`): no owner and no origin.
        let go_staged = r#"{"revision":"rev-first","worker":"","enrolment":""}"#.to_owned();
        let err = start(dir.path(), Some(go_staged)).expect_err("a 1.x folder is refused");
        assert!(err.contains("Desktop 1.x"), "{err}");
        assert_eq!(std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
        assert!(read_pairing_file(dir.path()).unwrap().is_none());
    }

    const OLD_SERVER: &str = "https://old-hub.example.test:8443";
    const NEW_SERVER: &str = "https://new-hub.example.test:8443";

    fn pending_earlier_version_file(dir: &Path) -> DesktopConfig {
        let cfg = DesktopConfig {
            pairing_revision: "rev-old".to_owned(),
            upstream_url: OLD_SERVER.to_owned(),
            mode: "follower".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        write_config_atomic(dir, &cfg).unwrap();
        cashpilot_desktop_runtime::crypto::write_private_atomic(
            &dir.join(FALLBACK_PAIRING_ALT),
            untagged_credential("rev-old").as_bytes(),
        )
        .unwrap();
        cfg
    }

    fn check_pending_earlier_version_file(
        dir: &Path,
        kc: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
    ) {
        for _ in 0..2 {
            complete_interrupted_publication_locked(dir, kc, &Ok(None), false).unwrap();
            let cfg = load_config(dir).unwrap().0;
            assert_eq!(cfg.upstream_url, OLD_SERVER);
            assert!(!dir.join(CARRY_FILE).exists());
            assert_eq!(cfg.mode, "follower");
            assert_eq!(cfg.pairing_revision, "rev-old");
            assert!(read_pairing_file(dir).unwrap().is_none());
            assert!(
                std::fs::read(dir.join(FALLBACK_PAIRING_ALT))
                    .is_ok_and(|v| v == untagged_credential("rev-old").as_bytes())
            );
        }
    }

    fn fail_earlier_version_replacement(
        kc: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
        crash: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = pending_earlier_version_file(dir.path());
        if crash {
            AFTER_SHARED_SLOT_WRITE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(|| panic!("stop after credential")))
            });
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            publish_pairing_locked_with(
                dir.path(),
                kc,
                &Ok(None),
                false,
                &mut cfg,
                "",
                NEW_SERVER,
                "next",
                "",
                false,
                |_, _| Err("injected pairing failure".to_owned()),
            )
        }));
        if crash {
            assert!(result.is_err());
            assert!(dir.path().join(CARRY_FILE).is_file());
        } else {
            assert!(
                result
                    .unwrap()
                    .is_err_and(|e| e.contains("injected pairing failure"))
            );
            assert!(!dir.path().join(CARRY_FILE).exists());
            assert!(
                std::fs::read(dir.path().join(FALLBACK_PAIRING_ALT))
                    .is_ok_and(|v| v == untagged_credential("rev-old").as_bytes())
            );
        }
        check_pending_earlier_version_file(dir.path(), kc);
        assert!(!dir.path().join(STAGED_PAIRING_FILE).exists());
    }

    #[test]
    fn earlier_version_fallback_replacement_shared_error() {
        fail_earlier_version_replacement(&SharedSlots::default(), false);
    }

    #[test]
    fn earlier_version_fallback_replacement_shared_crash() {
        let slots = SharedSlots::default();
        fail_earlier_version_replacement(&slots, true);
        assert!(slots.entry(ACCOUNT_PAIRING_ALT).is_none());
    }

    #[test]
    fn earlier_version_fallback_replacement_file_error() {
        fail_earlier_version_replacement(&FallbackOnly, false);
    }

    #[test]
    fn earlier_version_fallback_replacement_file_crash() {
        fail_earlier_version_replacement(&FallbackOnly, true);
    }

    #[test]
    fn earlier_version_fallback_replacement_shared_write_falls_back() {
        // Ownership allowed a shared write but the keychain rejected the set.
        // write_secret then uses the file despite the shared staging marker.
        for crash in [false, true] {
            let kc = FakeKeychain::default();
            kc.set_set_error(Some(crate::traits::KeychainError::LockedOrDenied(
                "locked".to_owned(),
            )));
            fail_earlier_version_replacement(&KeychainBackendAdapter(&kc), crash);
            assert!(kc.is_empty());
        }
    }

    const CARRY_FILE: &str = ".pairing-carry-over.json";

    fn interrupted_replacement(dir: &Path) -> DesktopConfig {
        let cfg = pending_earlier_version_file(dir);
        PendingCarryOver::preserve(dir, &cfg, "attempt")
            .unwrap()
            .unwrap();
        std::fs::remove_file(dir.join(FALLBACK_PAIRING_ALT)).unwrap();
        cfg
    }

    fn restart(dir: &Path) {
        complete_interrupted_publication_locked(dir, &SharedSlots::default(), &Ok(None), false)
            .unwrap();
    }

    #[test]
    fn carry_retry_after_an_earlier_version_changes_nothing_joins_or_leaves() {
        for choice in [None, Some(NEW_SERVER), Some("")] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            let mut cfg = pending_earlier_version_file(dir);
            let file = dir.join(FALLBACK_PAIRING_ALT);
            AFTER_SHARED_SLOT_WRITE
                .with(|hook| *hook.borrow_mut() = Some(Box::new(|| panic!("stop before marker"))));
            let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                publish_pairing_locked_with(
                    dir,
                    &FallbackOnly,
                    &Ok(None),
                    false,
                    &mut cfg,
                    "",
                    "https://attempt.example.test",
                    "next",
                    "",
                    false,
                    write_file_atomic,
                )
            }));
            assert!(stopped.is_err());
            assert!(dir.join(CARRY_FILE).exists());
            assert!(std::fs::read(&file).unwrap() != untagged_credential("rev-old").as_bytes());
            // Simulate the files written by an earlier version, which knows
            // nothing about the recovery record.
            if let Some(server) = choice {
                if server.is_empty() {
                    std::fs::remove_file(&file).unwrap();
                } else {
                    std::fs::write(&file, untagged_credential("later")).unwrap();
                }
                cfg = seed_pairing(dir, "later", server, true);
            }
            let kc = Arc::new(FakeKeychain::default());
            for _ in 0..2 {
                let (mut engines, _, _) = test_engines();
                engines.keychain = kc.clone();
                let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
                app.startup(StartupOptions::new(dir)).unwrap();
                assert_eq!(app.get_settings_state().unwrap().config.mode, cfg.mode);
                let disk = load_config(dir).unwrap().0;
                assert_eq!(disk.pairing_revision, cfg.pairing_revision);
                assert_eq!(disk.upstream_url, cfg.upstream_url);
                assert_eq!(disk.mode, cfg.mode);
                assert_eq!(
                    read_pairing_file(dir).unwrap().map(|p| p.server_url),
                    choice.map(str::to_owned)
                );
                assert!(!dir.join(CARRY_FILE).exists());
                if choice == Some("") {
                    assert!(!file.exists());
                } else {
                    assert!(
                        std::fs::read(&file).unwrap()
                            == untagged_credential(&cfg.pairing_revision).as_bytes()
                    );
                }
                app.shutdown().unwrap();
            }
        }
    }

    #[test]
    fn carry_retry_marker_dropped_preserves_the_saved_settings() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut cfg = interrupted_replacement(dir);
        cfg.pairing_revision.clear();
        cfg.upstream_url = NEW_SERVER.to_owned();
        write_config_atomic(dir, &cfg).unwrap();
        for _ in 0..2 {
            restart(dir);
            assert_eq!(load_config(dir).unwrap().0.upstream_url, NEW_SERVER);
            assert!(load_config(dir).unwrap().0.pairing_revision.is_empty());
            assert!(!dir.join(CARRY_FILE).exists());
            assert!(
                std::fs::read(dir.join(FALLBACK_PAIRING_ALT)).unwrap()
                    == untagged_credential("rev-old").as_bytes()
            );
        }
        publish_pairing_locked_with(
            dir,
            &FallbackOnly,
            &Ok(None),
            false,
            &mut cfg,
            "",
            NEW_SERVER,
            "next",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();
        for _ in 0..2 {
            restart(dir);
            assert_eq!(
                read_pairing_file(dir).unwrap().unwrap().revision,
                cfg.pairing_revision
            );
        }
    }

    #[test]
    fn carry_retry_interruption_before_another_marker() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        interrupted_replacement(dir);
        std::fs::write(
            dir.join(FALLBACK_PAIRING_ALT),
            untagged_credential("other-attempt"),
        )
        .unwrap();
        check_pending_earlier_version_file(dir, &SharedSlots::default());
    }

    #[test]
    fn carry_retry_unmatched_marker_is_not_a_commit() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut cfg = interrupted_replacement(dir);
        cfg.pairing_revision = "another".to_owned();
        cfg.upstream_url = NEW_SERVER.to_owned();
        write_config_atomic(dir, &cfg).unwrap();
        std::fs::write(
            dir.join(FALLBACK_PAIRING_ALT),
            untagged_credential("another"),
        )
        .unwrap();
        for _ in 0..2 {
            restart(dir);
            assert!(dir.join(CARRY_FILE).is_file());
            assert_eq!(load_config(dir).unwrap().0.pairing_revision, "another");
            assert!(
                std::fs::read(dir.join(FALLBACK_PAIRING_ALT)).unwrap()
                    == untagged_credential("another").as_bytes()
            );
        }
    }

    #[test]
    fn carry_retry_invalid_record_never_overrides_current_state() {
        for kind in ["invalid", "oversized", "directory", "link"] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            let mut cfg = seed_pairing(dir, "current", NEW_SERVER, true);
            let file = dir.join(CARRY_FILE);
            let target = dir.join("target");
            match kind {
                "invalid" => std::fs::write(&file, b"{").unwrap(),
                "oversized" => std::fs::File::create(&file)
                    .unwrap()
                    .set_len(600 * 1024)
                    .unwrap(),
                "directory" => std::fs::create_dir(&file).unwrap(),
                #[cfg(unix)]
                "link" => {
                    std::fs::write(&target, b"untouched").unwrap();
                    std::os::unix::fs::symlink(&target, &file).unwrap();
                }
                _ => continue,
            }
            for _ in 0..2 {
                restart(dir);
                assert_eq!(load_config(dir).unwrap().0.pairing_revision, "current");
            }
            publish_pairing_locked_with(
                dir,
                &SharedSlots::default(),
                &Ok(None),
                false,
                &mut cfg,
                "current",
                "",
                "",
                "",
                true,
                write_file_atomic,
            )
            .unwrap();
            restart(dir);
            assert_eq!(load_config(dir).unwrap().0.mode, "lead");
            if kind == "link" {
                assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
                assert!(file.is_symlink());
            }
        }
    }

    #[test]
    fn carry_retry_unreadable_record_allows_a_fresh_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut cfg = pending_earlier_version_file(dir);
        let damaged = dir.join(CARRY_FILE);
        let spare = dir.join(".pairing-carry-over-next.json");
        std::fs::create_dir(&damaged).unwrap();
        AFTER_SHARED_SLOT_WRITE
            .with(|hook| *hook.borrow_mut() = Some(Box::new(|| panic!("stop before marker"))));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            publish_pairing_locked_with(
                dir,
                &FallbackOnly,
                &Ok(None),
                false,
                &mut cfg,
                "",
                NEW_SERVER,
                "next",
                "",
                false,
                write_file_atomic,
            )
        }));
        assert!(result.is_err());
        assert!(spare.is_file());
        for _ in 0..2 {
            restart(dir);
            assert!(damaged.is_dir());
            assert!(!spare.exists());
            assert!(
                std::fs::read(dir.join(FALLBACK_PAIRING_ALT)).unwrap()
                    == untagged_credential("rev-old").as_bytes()
            );
            assert_eq!(load_config(dir).unwrap().0.upstream_url, OLD_SERVER);
        }
        publish_pairing_locked_with(
            dir,
            &FallbackOnly,
            &Ok(None),
            false,
            &mut cfg,
            "",
            NEW_SERVER,
            "next",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();
        assert!(!spare.exists());
        restart(dir);
        assert_eq!(
            read_pairing_file(dir).unwrap().unwrap().server_url,
            NEW_SERVER
        );
        assert!(damaged.is_dir());
    }

    #[test]
    fn carry_retry_commit_survives_failed_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut cfg = pending_earlier_version_file(dir);
        let backup = dir.join(CARRY_FILE);
        let held = dir.join("held");
        let published = publish_pairing_locked_with(
            dir,
            &FallbackOnly,
            &Ok(None),
            false,
            &mut cfg,
            "",
            NEW_SERVER,
            "next",
            "",
            false,
            |path, bytes| {
                write_file_atomic(path, bytes)?;
                std::fs::rename(&backup, &held).unwrap();
                std::fs::create_dir(&backup).unwrap();
                Ok(())
            },
        );
        assert!(published.is_ok());
        restart(dir);
        std::fs::remove_dir(&backup).unwrap();
        std::fs::rename(held, &backup).unwrap();
        for _ in 0..2 {
            restart(dir);
            assert!(!backup.exists());
            assert_eq!(
                read_pairing_file(dir).unwrap().unwrap().revision,
                cfg.pairing_revision
            );
        }
    }

    #[test]
    fn carry_retry_failed_restore_reports_both_errors() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut cfg = pending_earlier_version_file(dir);
        let file = dir.join(FALLBACK_PAIRING_ALT);
        let err = publish_pairing_locked_with(
            dir,
            &FallbackOnly,
            &Ok(None),
            false,
            &mut cfg,
            "",
            NEW_SERVER,
            "next",
            "",
            false,
            |_, _| {
                std::fs::remove_file(&file).unwrap();
                std::fs::create_dir(&file).unwrap();
                Err("pairing write injected".to_owned())
            },
        )
        .unwrap_err();
        assert!(err.contains("pairing write injected") && err.contains(CARRY_FILE));
        std::fs::remove_dir(&file).unwrap();
        check_pending_earlier_version_file(dir, &SharedSlots::default());
    }

    #[test]
    fn carry_retry_app_rolls_back_unproven_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut cfg = interrupted_replacement(dir);
        cfg.pairing_revision = "attempt".to_owned();
        cfg.upstream_url = NEW_SERVER.to_owned();
        write_config_atomic(dir, &cfg).unwrap();
        // The new credential did not survive. There is no owner proof to join.
        check_pending_earlier_version_file(dir, &SharedSlots::default());
    }

    #[test]
    fn earlier_version_fallback_replacement_marker_and_commit_boundaries() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Stop {
            ConfigWrite,
            ConfigSync,
            AfterConfig,
            RollbackSync,
            AfterPairing,
            Committed,
        }
        use Stop::*;
        for shared in [false, true] {
            for stop in [
                ConfigWrite,
                ConfigSync,
                AfterConfig,
                RollbackSync,
                AfterPairing,
                Committed,
            ] {
                let temp = tempfile::tempdir().unwrap();
                let dir = temp.path();
                let mut cfg = pending_earlier_version_file(dir);
                let slots = SharedSlots::default();
                let kc: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend =
                    if shared { &slots } else { &FallbackOnly };
                let backup = dir.join(CARRY_FILE);
                let file = dir.join(FALLBACK_PAIRING_ALT);
                let config = dir.join(CONFIG_FILE);
                let saved = dir.join("original");
                if stop == ConfigWrite {
                    let original = config.clone();
                    let saved = saved.clone();
                    AFTER_SHARED_SLOT_WRITE.with(|hook| {
                        *hook.borrow_mut() = Some(Box::new(move || {
                            std::fs::rename(&original, saved).unwrap();
                            std::fs::create_dir(original).unwrap();
                        }))
                    });
                }
                let _fail_sync = (stop == ConfigSync).then(FailConfigSyncAfterPublishGuard::enable);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    publish_pairing_locked_with(
                        dir,
                        kc,
                        &Ok(None),
                        false,
                        &mut cfg,
                        "",
                        NEW_SERVER,
                        "next",
                        "",
                        false,
                        |path, bytes| {
                            match stop {
                                AfterConfig => panic!("stop after config"),
                                RollbackSync => {
                                    FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(true));
                                    return Err("injected".to_owned());
                                }
                                _ => {}
                            }
                            write_file_atomic(path, bytes)?;
                            if stop == AfterPairing {
                                panic!("stop after pairing");
                            }
                            Ok(())
                        },
                    )
                }));
                match stop {
                    ConfigWrite => {
                        std::fs::remove_dir(&config).unwrap();
                        std::fs::rename(saved, config).unwrap();
                        assert!(result.unwrap().is_err());
                        assert!(!backup.exists());
                    }
                    ConfigSync | RollbackSync => assert!(result.unwrap().is_err()),
                    AfterConfig | AfterPairing => assert!(result.is_err()),
                    Committed => {
                        assert!(result.unwrap().is_ok());
                        assert!(!backup.exists());
                    }
                }
                if !matches!(stop, ConfigWrite | Committed) {
                    assert!(backup.is_file());
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        assert_eq!(
                            backup.metadata().unwrap().permissions().mode() & 0o777,
                            0o600
                        );
                    }
                }
                if matches!(stop, ConfigWrite | RollbackSync) {
                    check_pending_earlier_version_file(dir, kc);
                    assert!(slots.entry(ACCOUNT_PAIRING_ALT).is_none());
                } else {
                    for _ in 0..2 {
                        complete_interrupted_publication_locked(dir, kc, &Ok(None), false).unwrap();
                        assert!(!backup.exists(), "first recovery must finish cleanup");
                        let cfg = load_config(dir).unwrap().0;
                        let (pairing, cred) =
                            read_pairing_owned_with_backend(dir, kc).unwrap().unwrap();
                        assert_eq!(cfg.mode, "follower");
                        assert_eq!(cfg.upstream_url, NEW_SERVER);
                        assert_eq!(pairing.server_url, NEW_SERVER);
                        assert_eq!(pairing.revision, cfg.pairing_revision);
                        assert!(cred.is_some_and(|c| c.enrolment == "next"));
                        assert_eq!(file.exists(), !shared);
                    }
                }
                assert!(!backup.exists());
                assert!(!dir.join(STAGED_PAIRING_FILE).exists());
            }
        }
    }

    #[test]
    fn earlier_version_fallback_replacement_backup_and_restore_are_retryable() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let cfg = pending_earlier_version_file(dir);
        let backup = dir.join(CARRY_FILE);
        let file = dir.join(FALLBACK_PAIRING_ALT);
        // Neither a backup nor its spare may overwrite an unreadable record.
        let spare = dir.join(".pairing-carry-over-next.json");
        std::fs::create_dir(&backup).unwrap();
        std::fs::create_dir(&spare).unwrap();
        assert!(PendingCarryOver::preserve(dir, &cfg, "new").is_err());
        std::fs::remove_dir(&backup).unwrap();
        std::fs::remove_dir(&spare).unwrap();
        check_pending_earlier_version_file(dir, &SharedSlots::default());
        // A stop just after the durable backup, before a credential write.
        PendingCarryOver::preserve(dir, &cfg, "new")
            .unwrap()
            .unwrap();
        assert!(backup.is_file());
        check_pending_earlier_version_file(dir, &SharedSlots::default());
        // Make a restore fail after a credential write, then retry it.
        PendingCarryOver::preserve(dir, &cfg, "new")
            .unwrap()
            .unwrap();
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        restart(dir);
        assert!(backup.exists());
        assert_eq!(load_config(dir).unwrap().0.upstream_url, OLD_SERVER);
        std::fs::remove_dir(&file).unwrap();
        check_pending_earlier_version_file(dir, &SharedSlots::default());
    }

    /// A Go 2.x carry-over stopped after its marker, whose shared 1.x keychain accounts
    /// another folder's publication deleted since (Go `pairing.go:118-124`): the start
    /// succeeds and changes nothing, twice, as Go does (`mode.go:431-463`). A Leave from
    /// Settings then publishes over the stopped revision (Go `pairing.go:74-112`).
    #[tokio::test]
    async fn interrupted_go_carry_over_whose_key_another_folder_retired_waits_for_the_user() {
        use crate::traits::Keychain;
        const SERVER: &str = "https://new-hub.example.test:8443";
        let kc = Arc::new(FakeKeychain::default());
        let legacy = cashpilot_desktop_runtime::keychain::ACCOUNT_LEGACY_ENROL;
        kc.set(
            KEYRING_SERVICE,
            legacy,
            &Secret::new(["legacy", "enrol", "value"].join("-")),
        )
        .unwrap();
        let go_staged = r#"{"revision":"rev-go","worker":"","enrolment":""}"#;
        kc.set(
            KEYRING_SERVICE,
            ACCOUNT_PAIRING_ALT,
            &Secret::new(go_staged.to_owned()),
        )
        .unwrap();
        let dir = tempfile::TempDir::new().unwrap();
        write_config_atomic(
            dir.path(),
            &DesktopConfig {
                mode: "follower".to_owned(),
                upstream_url: SERVER.to_owned(),
                pairing_revision: "rev-go".to_owned(),
                first_run_complete: true,
                ..DesktopConfig::default()
            },
        )
        .unwrap();
        let before = std::fs::read(dir.path().join(CONFIG_FILE)).unwrap();

        // Another folder publishes through the app's own publication.
        let other = tempfile::TempDir::new().unwrap();
        publish_pairing_locked_with(
            other.path(),
            &KeychainBackendAdapter(kc.as_ref()),
            &Ok(None),
            false,
            &mut DesktopConfig::default(),
            "",
            "https://other-hub.example.test:8443",
            "enr-other",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();
        assert!(kc.get(KEYRING_SERVICE, legacy).is_err());

        let start = || {
            let (mut engines, _, _) = test_engines();
            engines.keychain = Arc::clone(&kc) as Arc<dyn Keychain>;
            let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
            app.startup(start_current(dir.path()))
                .expect("the start succeeds");
            app
        };
        for _ in 0..2 {
            let app = start();
            assert_eq!(std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
            assert!(read_pairing_file(dir.path()).unwrap().is_none());
            assert_eq!(app.get_settings_state().unwrap().config.mode, "follower");
        }

        let leave = BTreeMap::from([
            ("upstreamUrl".to_owned(), String::new()),
            ("upstreamKey".to_owned(), String::new()),
        ]);
        start().save_settings(&leave).await.unwrap();
        let (cfg, _) = load_config(dir.path()).unwrap();
        let left = read_pairing_file(dir.path()).unwrap().unwrap();
        assert_eq!(cfg.pairing_revision, left.revision);
        assert_ne!(left.revision, "rev-go");
        assert_eq!(
            (
                left.server_url.as_str(),
                cfg.upstream_url.as_str(),
                cfg.mode.as_str()
            ),
            ("", "", "lead")
        );
    }

    /// A first join from a folder whose client ID cannot be read stages an untagged
    /// credential in its own fallback file. That record is this build's (it carries
    /// this build's origin), not a Go 2.x carry-over. So once the damaged client ID is
    /// gone, with another folder's shared 1.x enrolment account in the keychain and no
    /// 1.x file here, the start rolls the join back to the not-joined state, and this
    /// start and the next both run instead of refusing a 1.x folder.
    #[test]
    fn interrupted_untagged_first_join_this_build_staged_is_no_1x_carry_over() {
        use crate::traits::Keychain;
        const NEW: &str = "https://new-hub.example.test:8443";
        let dir = tempfile::TempDir::new().unwrap();
        write_config_atomic(
            dir.path(),
            &DesktopConfig {
                mode: "lead".to_owned(),
                first_run_complete: true,
                ..DesktopConfig::default()
            },
        )
        .unwrap();
        let id_file = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path());
        std::fs::create_dir_all(id_file.parent().unwrap()).unwrap();
        std::fs::write(&id_file, "not json").unwrap();
        assert_eq!(pairing_owner_id(dir.path()), "");
        let kc = Arc::new(FakeKeychain::default());
        kc.set(
            KEYRING_SERVICE,
            cashpilot_desktop_runtime::keychain::ACCOUNT_LEGACY_ENROL,
            &Secret::new(["legacy", "enrol", "value"].join("-")),
        )
        .unwrap();

        // The process stops right after the config marker: what config.json and the
        // staged slot hold when pairing.json would be written is put back after the
        // writer's own rollback.
        let (_, fallback) = pairing_slot(true);
        let at_marker = std::cell::RefCell::new(None);
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        publish_pairing_locked_with(
            dir.path(),
            &KeychainBackendAdapter(kc.as_ref()),
            &Ok(None),
            false,
            &mut cfg,
            "",
            NEW,
            "enr-first",
            "",
            false,
            |_, _| {
                *at_marker.borrow_mut() = Some((
                    std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
                    std::fs::read(dir.path().join(fallback)).unwrap(),
                ));
                Err("stopped after the marker".to_owned())
            },
        )
        .expect_err("the publication stops");
        let (marked, staged) = at_marker.into_inner().expect("the marker was written");
        std::fs::write(dir.path().join(CONFIG_FILE), marked).unwrap();
        std::fs::write(dir.path().join(fallback), &staged).unwrap();
        let staged: serde_json::Value = serde_json::from_slice(&staged).unwrap();
        assert!(staged.get("owner").is_none(), "no owner ID, no owner tag");
        assert!(read_pairing_file(dir.path()).unwrap().is_none());
        std::fs::remove_file(&id_file).unwrap();

        for start in 0..2 {
            let mut engines = engines_with(
                Arc::new(crate::traits::FakeLanFence::default()),
                Arc::new(crate::traits::FakeFirewall::new(true)),
            );
            engines.keychain = Arc::clone(&kc) as Arc<dyn Keychain>;
            let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
            if let Err(err) = app.startup(start_current(dir.path())) {
                panic!("start {start} must run: {err}");
            }
            let (cfg, _) = load_config(dir.path()).unwrap();
            assert_eq!(
                (
                    cfg.pairing_revision.as_str(),
                    cfg.upstream_url.as_str(),
                    cfg.mode.as_str()
                ),
                ("", "", "lead"),
                "start {start}: back to the not-joined state"
            );
            assert!(read_pairing_file(dir.path()).unwrap().is_none());
        }
    }

    /// An interrupted join whose proof can only sit in an unreachable keychain is left
    /// as it is, so the next start retries. On a keychain that may be absent this is no
    /// error: the start runs with the change inactive (the shared policy,
    /// `staged_keychain_entry`). A proof in the fallback file still completes it.
    #[test]
    fn interrupted_join_with_unavailable_keychain_is_kept_for_retry() {
        use cashpilot_desktop_runtime::keychain::KeychainError;
        struct UnavailSecretService;
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for UnavailSecretService {
            fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }
        const OLD: &str = "https://old-hub.example.test:8443";
        const NEW: &str = "https://new-hub.example.test:8443";
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-old", OLD, false);
        cfg.pairing_revision = "rev-new".to_owned();
        cfg.upstream_url = NEW.to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();
        let owner = pairing_owner_id(dir.path());

        let recovered = complete_interrupted_publication_locked(
            dir.path(),
            &UnavailSecretService,
            &Ok(None),
            false,
        )
        .expect("an unreachable optional keychain does not fail the start");
        assert!(recovered.is_none(), "nothing is recovered");
        let (cfg, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            (cfg.pairing_revision.as_str(), cfg.upstream_url.as_str()),
            ("rev-new", NEW),
            "the pending join is not rolled back"
        );
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-old"
        );

        // Positive control: the same proof in the fallback file completes the join.
        let (_, fallback) = pairing_slot(true);
        std::fs::write(
            dir.path().join(fallback),
            serde_json::to_string(&OwnedPairingCredential {
                revision: "rev-new",
                worker: "",
                enrolment: "enr-new",
                owner: &owner,
            })
            .unwrap(),
        )
        .unwrap();
        complete_interrupted_publication_locked(
            dir.path(),
            &UnavailSecretService,
            &Ok(None),
            false,
        )
        .unwrap();
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-new"
        );
    }

    /// On a computer with no Secret Service, an interrupted join whose fallback file is
    /// gone or holds only whitespace cannot be checked: its staged key may sit in a
    /// keychain that is only down for now. The start runs with the change inactive and
    /// changes no file (the shared policy, `staged_keychain_entry`), and so does the
    /// start after it. A later start that can read the keychain completes the join
    /// when the keychain proves it, and rolls it back to the old pairing when it does
    /// not.
    #[test]
    fn headless_interrupted_join_without_a_fallback_starts_inactive_and_resolves_later() {
        use crate::traits::{Keychain, KeychainError};
        const OLD: &str = "https://old-hub.example.test:8443";
        const NEW: &str = "https://new-hub.example.test:8443";
        let start = |dir: &Path, kc: &Arc<FakeKeychain>| {
            let mut engines = engines_with(
                Arc::new(crate::traits::FakeLanFence::default()),
                Arc::new(crate::traits::FakeFirewall::new(true)),
            );
            engines.keychain = Arc::clone(kc) as Arc<dyn Keychain>;
            let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
            app.startup(StartupOptions::new(dir)).map(|_| ())
        };
        for fallback in [None, Some(" \n")] {
            for proven in [true, false] {
                let case = format!("fallback {fallback:?}, keychain proof {proven}");
                let dir = tempfile::TempDir::new().unwrap();
                let mut cfg = seed_pairing(dir.path(), "rev-old", OLD, false);
                cfg.pairing_revision = "rev-new".to_owned();
                cfg.upstream_url = NEW.to_owned();
                write_config_atomic(dir.path(), &cfg).unwrap();
                let owner = pairing_owner_id(dir.path());
                let (account, fallback_name) = pairing_slot(true);
                if let Some(raw) = fallback {
                    std::fs::write(dir.path().join(fallback_name), raw).unwrap();
                }
                let kc = Arc::new(FakeKeychain::new(false));
                if proven {
                    let staged = serde_json::to_string(&OwnedPairingCredential {
                        revision: "rev-new",
                        worker: "",
                        enrolment: "enr-new",
                        owner: &owner,
                    })
                    .unwrap();
                    kc.set(KEYRING_SERVICE, account, &Secret::new(staged))
                        .unwrap();
                }
                kc.set_get_error(Some(KeychainError::Unavailable(
                    "no Secret Service".to_owned(),
                )));
                let config_before = std::fs::read(dir.path().join(CONFIG_FILE)).unwrap();
                let pairing_before = std::fs::read(dir.path().join(PAIRING_FILE)).unwrap();

                for attempt in 0..2 {
                    if let Err(err) = start(dir.path(), &kc) {
                        panic!("{case}: headless start {attempt} must run: {err}");
                    }
                    assert_eq!(
                        std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
                        config_before,
                        "{case}: start {attempt} keeps the marker"
                    );
                    assert_eq!(
                        std::fs::read(dir.path().join(PAIRING_FILE)).unwrap(),
                        pairing_before,
                        "{case}: start {attempt} keeps pairing.json"
                    );
                }

                kc.set_get_error(None);
                if let Err(err) = start(dir.path(), &kc) {
                    panic!("{case}: the start with a readable keychain must run: {err}");
                }
                let (cfg, _) = load_config(dir.path()).unwrap();
                let pairing = read_pairing_file(dir.path()).unwrap().unwrap();
                let expected = if proven {
                    ("rev-new", NEW)
                } else {
                    ("rev-old", OLD)
                };
                assert_eq!(
                    (cfg.pairing_revision.as_str(), cfg.upstream_url.as_str()),
                    expected,
                    "{case}: config.json after the readable start"
                );
                assert_eq!(pairing.revision, expected.0, "{case}: pairing.json");
            }
        }
    }

    /// The app ends between the two writes of a join that Settings saved. The start that takes
    /// the join back turns the hub on again, unless the user turned it off meanwhile. A join that
    /// is completed keeps it off.
    #[tokio::test]
    async fn a_join_that_is_taken_back_turns_the_hub_on_again() {
        use crate::traits::{Keychain, KeychainError};
        let start = |dir: &Path, kc: &Arc<FakeKeychain>| {
            let (mut engines, _, _) = test_engines();
            engines.keychain = Arc::clone(kc) as Arc<dyn Keychain>;
            let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
            app.startup(start_current(dir)).unwrap();
            app
        };
        const OLD: &str = "https://old.example.test:8443";
        for (server_before, hub_before, choices, proven, hub_after) in [
            ("", true, &[][..], false, true),
            ("", false, &[], false, false),
            ("", true, &["false"], false, false),
            ("", true, &["true"], false, true),
            ("", false, &["true"], false, true),
            ("", true, &["false", "true"], false, true),
            ("", false, &["true", "false"], false, false),
            ("", true, &[], true, false),
            ("", false, &["true"], true, false),
            // It goes back to the server from before. A member never becomes a hub by that.
            (OLD, false, &["true"], false, false),
            (OLD, false, &["false", "true"], false, false),
            (OLD, true, &[], false, true),
        ] {
            let case = format!(
                "from {server_before:?}, hub {hub_before}, choices {choices:?}, proven {proven}"
            );
            let dir = tempfile::TempDir::new().unwrap();
            let mut cfg = seed_pairing(dir.path(), "rev-old", server_before, false);
            cfg.fleet_server_enabled = hub_before;
            save_config(dir.path(), &cfg).unwrap();
            let kc = Arc::new(FakeKeychain::new(false));
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                publish_pairing_locked_with(
                    dir.path(),
                    &KeychainBackendAdapter(kc.as_ref()),
                    &Ok(None),
                    false,
                    &mut cfg,
                    "rev-old",
                    "https://hub.example.test:8443",
                    "enr",
                    "",
                    false,
                    |_path, _bytes| panic!("crash"),
                )
            }));
            let (now, _) = load_config(dir.path()).unwrap();
            assert_eq!(now.mode, "follower", "{case}");
            assert!(!now.fleet_server_enabled, "{case}");
            assert_eq!(now.hub_note().is_some(), hub_before, "{case}");
            if !proven {
                let (account, fallback) = pairing_slot(true);
                let _ = kc.delete(KEYRING_SERVICE, account);
                let _ = std::fs::remove_file(dir.path().join(fallback));
            }

            // Nothing can tell yet whether the join is proven, and the user saves the switch.
            for &choice in choices {
                let down = KeychainError::Unavailable("no Secret Service".to_owned());
                kc.set_get_error(Some(down));
                let app = start(dir.path(), &kc);
                let switch = BTreeMap::from([("fleetServerEnabled".to_owned(), choice.to_owned())]);
                app.save_settings(&switch).await.unwrap();
                app.shutdown().unwrap();
                let (now, _) = load_config(dir.path()).unwrap();
                assert_eq!(now.mode, "follower", "{case}");
                assert!(!now.fleet_server_enabled, "{case}: a member is no hub");
                kc.set_get_error(None);
            }

            let app = start(dir.path(), &kc);
            let (now, _) = load_config(dir.path()).unwrap();
            let member = proven || !server_before.is_empty();
            assert_eq!(now.mode == "follower", member, "{case}");
            assert_eq!(now.fleet_server_enabled, hub_after, "{case}");
            assert_eq!(live_config(&app).fleet_server_enabled, hub_after, "{case}");
            if proven {
                // The join is complete, so "on" changes nothing and leaves no note.
                let switch = BTreeMap::from([("fleetServerEnabled".to_owned(), "true".to_owned())]);
                app.save_settings(&switch).await.unwrap();
                let (now, _) = load_config(dir.path()).unwrap();
                assert!(!now.fleet_server_enabled, "{case}: a member is no hub");
                assert_eq!(now.hub_note(), None, "{case}");
            }
            app.shutdown().unwrap();
        }
    }

    /// Carried row D19, deliberate: while an interrupted join cannot be checked (no
    /// Secret Service, no fallback value), the app starts, but the direct Settings
    /// publications, an address-only join and a Leave, are both refused by the
    /// "earlier pairing change has not completed" guard, so neither is published over
    /// the unknown pending change. Go publishes over it (`internal/config/pairing.go:74-112`
    /// never looks at an earlier marker). A join with a key goes through the enroller and
    /// the fleet mode paths, not this guard, so this test does not cover them. Once a
    /// start can read the keychain and resolves the change, a direct join works again.
    #[tokio::test]
    async fn headless_unchecked_join_blocks_join_and_leave_until_resolved() {
        use crate::traits::{Keychain, KeychainError};
        const OLD: &str = "https://old-hub.example.test:8443";
        const NEW: &str = "https://new-hub.example.test:8443";
        const OTHER: &str = "https://other-hub.example.test:8443";
        let start = |dir: &Path, kc: &Arc<FakeKeychain>| {
            let (mut engines, _, _) = test_engines();
            engines.keychain = Arc::clone(kc) as Arc<dyn Keychain>;
            let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
            app.startup(start_current(dir))
                .map(|_| app)
                .unwrap_or_else(|e| panic!("start must run: {e}"))
        };
        for fallback in [None, Some(" \n")] {
            let case = format!("fallback {fallback:?}");
            let dir = tempfile::TempDir::new().unwrap();
            let mut cfg = seed_pairing(dir.path(), "rev-old", OLD, false);
            cfg.first_run_complete = true;
            cfg.pairing_revision = "rev-new".to_owned();
            cfg.upstream_url = NEW.to_owned();
            write_config_atomic(dir.path(), &cfg).unwrap();
            let (_, fallback_name) = pairing_slot(true);
            if let Some(raw) = fallback {
                std::fs::write(dir.path().join(fallback_name), raw).unwrap();
            }
            let kc = Arc::new(FakeKeychain::new(false));
            kc.set_get_error(Some(KeychainError::Unavailable(
                "no Secret Service".to_owned(),
            )));
            let config_before = std::fs::read(dir.path().join(CONFIG_FILE)).unwrap();
            let pairing_before = std::fs::read(dir.path().join(PAIRING_FILE)).unwrap();

            let app = start(dir.path(), &kc);
            let mut join = BTreeMap::new();
            join.insert("upstreamUrl".to_owned(), OTHER.to_owned());
            let mut leave = BTreeMap::new();
            leave.insert("upstreamUrl".to_owned(), String::new());
            for (what, vals) in [("join", &join), ("leave", &leave)] {
                let err = app
                    .save_settings(vals)
                    .await
                    .expect_err(&format!("{case}: a {what} over the unchecked change"));
                assert!(
                    err.contains("has not completed"),
                    "{case}: {what}: unexpected error: {err}"
                );
                assert_eq!(
                    std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
                    config_before,
                    "{case}: {what} keeps the marker"
                );
                assert_eq!(
                    std::fs::read(dir.path().join(PAIRING_FILE)).unwrap(),
                    pairing_before,
                    "{case}: {what} keeps pairing.json"
                );
            }
            app.shutdown().unwrap();

            // A start that can read the keychain finds no proof and rolls back; a join
            // then goes through.
            kc.set_get_error(None);
            let app = start(dir.path(), &kc);
            assert_eq!(
                read_pairing_file(dir.path()).unwrap().unwrap().revision,
                "rev-old",
                "{case}: the readable start resolved the change"
            );
            app.save_settings(&join)
                .await
                .unwrap_or_else(|e| panic!("{case}: a join after the change resolved: {e}"));
            let p = read_pairing_file(dir.path()).unwrap().unwrap();
            assert_ne!(p.revision, "rev-old", "{case}: the join published");
            assert_eq!(p.server_url, OTHER, "{case}: the join published");
            app.shutdown().unwrap();
        }
    }

    /// On a computer with no Secret Service the fallback file is the store, so a staged
    /// credential there that does not prove the join (Go's untagged one, or another
    /// folder's) rolls the join back on the first start, as before, instead of failing
    /// every start on the keychain read.
    #[test]
    fn headless_interrupted_join_without_proof_rolls_back_on_first_start() {
        use cashpilot_desktop_runtime::keychain::KeychainError;
        struct NoSecretService;
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for NoSecretService {
            fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("no Secret Service".to_owned()))
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }
        const OLD: &str = "https://old-hub.example.test:8443";
        const NEW: &str = "https://new-hub.example.test:8443";
        let staged = [
            // Go 2.x stages an untagged credential (`internal/config/pairing.go:97-106`).
            r#"{"revision":"rev-new","enrolment":"enr-new"}"#.to_owned(),
            // A folder moved since the join: the owner tag no longer matches.
            serde_json::to_string(&OwnedPairingCredential {
                revision: "rev-new",
                worker: "",
                enrolment: "enr-new",
                owner: "someone-else@/elsewhere",
            })
            .unwrap(),
        ];
        for raw in staged {
            let dir = tempfile::TempDir::new().unwrap();
            let mut cfg = seed_pairing(dir.path(), "rev-old", OLD, false);
            cfg.pairing_revision = "rev-new".to_owned();
            cfg.upstream_url = NEW.to_owned();
            write_config_atomic(dir.path(), &cfg).unwrap();
            // A client ID, so the check reaches the keychain read.
            assert!(!pairing_owner_id(dir.path()).is_empty());
            let (_, fallback) = pairing_slot(true);
            std::fs::write(dir.path().join(fallback), &raw).unwrap();

            complete_interrupted_publication_locked(dir.path(), &NoSecretService, &Ok(None), false)
                .map(|_| ())
                .expect("a headless start must not fail on the keychain read");
            let (cfg, _) = load_config(dir.path()).unwrap();
            assert_eq!(
                (cfg.pairing_revision.as_str(), cfg.upstream_url.as_str()),
                ("rev-old", OLD),
                "the unproven join rolls back"
            );
        }
    }

    /// A start adopts an interrupted join only when its staged credential proves it:
    /// the marker's revision, in the slot the publication used, tagged with this
    /// folder's exact owner ID. Anything else rolls back to the old pairing, which the
    /// start then runs on. An unreadable client ID fails the start and changes no file.
    #[test]
    fn interrupted_join_is_adopted_at_startup_only_with_its_proof() {
        use crate::traits::Keychain;
        const OLD: &str = "https://old-hub.example.test:8443";
        const NEW: &str = "https://new-hub.example.test:8443";
        let start = |dir: &Path, staged: Option<String>| {
            let kc = Arc::new(FakeKeychain::default());
            if let Some(raw) = staged {
                kc.set(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT, &Secret::new(raw))
                    .unwrap();
            }
            let mut engines = engines_with(
                Arc::new(crate::traits::FakeLanFence::default()),
                Arc::new(crate::traits::FakeFirewall::new(true)),
            );
            engines.keychain = Arc::clone(&kc) as Arc<dyn Keychain>;
            let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
            (app.startup(StartupOptions::new(dir)).map(|_| ()), kc)
        };
        // pairing.json at rev-old (slot ACCOUNT_PAIRING); config.json marks the join to
        // rev-new, which the publication staged in the alternate slot.
        let stopped_join = || {
            let dir = tempfile::TempDir::new().unwrap();
            let mut cfg = seed_pairing(dir.path(), "rev-old", OLD, false);
            cfg.pairing_revision = "rev-new".to_owned();
            cfg.upstream_url = NEW.to_owned();
            write_config_atomic(dir.path(), &cfg).unwrap();
            let owner = pairing_owner_id(dir.path());
            (dir, owner)
        };
        let staged = |revision: &str, owner: &str| {
            serde_json::to_string(&OwnedPairingCredential {
                revision,
                worker: "",
                enrolment: "enr-new",
                owner,
            })
            .unwrap()
        };

        // Proven: adopted.
        let (dir, owner) = stopped_join();
        let (res, _) = start(dir.path(), Some(staged("rev-new", &owner)));
        res.unwrap();
        // Go's compact bytes (`pairing.go:278`).
        assert_eq!(
            std::fs::read_to_string(dir.path().join(PAIRING_FILE)).unwrap(),
            format!(r#"{{"revision":"rev-new","serverUrl":"{NEW}","alternate":true}}"#)
        );

        // Another folder's tag, a stale revision, or no staged credential: rolled back.
        for case in ["foreign", "stale", "missing"] {
            let (dir, owner) = stopped_join();
            let cred = match case {
                "foreign" => Some(staged("rev-new", "other-id@/other/folder")),
                "stale" => Some(staged("rev-older", &owner)),
                _ => None,
            };
            let foreign = cred.clone();
            let (res, kc) = start(dir.path(), cred);
            res.unwrap_or_else(|e| panic!("{case}: {e}"));
            let pairing = read_pairing_file(dir.path()).unwrap().unwrap();
            assert_eq!(pairing.revision, "rev-old", "{case}: never adopted");
            let (cfg, _) = load_config(dir.path()).unwrap();
            assert_eq!(
                (cfg.pairing_revision.as_str(), cfg.upstream_url.as_str()),
                ("rev-old", OLD),
                "{case}: rolled back to the pairing that was live"
            );
            if case == "foreign" {
                assert_eq!(
                    kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT)
                        .ok()
                        .map(|s| s.expose().to_owned()),
                    foreign,
                    "another folder's entry is left alone"
                );
            }
        }

        // A first join (no pairing.json) with no proof: config.json goes back to the
        // exact bytes it had before the join, and the start succeeds.
        let dir = tempfile::TempDir::new().unwrap();
        write_config_atomic(
            dir.path(),
            &DesktopConfig {
                mode: "lead".to_owned(),
                first_run_complete: true,
                ..DesktopConfig::default()
            },
        )
        .unwrap();
        let before = std::fs::read(dir.path().join(CONFIG_FILE)).unwrap();
        let _ = pairing_owner_id(dir.path());
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        cfg.pairing_revision = "rev-first".to_owned();
        cfg.upstream_url = NEW.to_owned();
        cfg.mode = "follower".to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();
        let (res, _) = start(dir.path(), None);
        res.unwrap();
        assert_eq!(std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
        assert!(read_pairing_file(dir.path()).unwrap().is_none());

        // A 1.x carry-over stopped after its marker with no proof. This build refuses a 1.x
        // folder (D5), on this start and the next, and changes nothing: the 1.x server,
        // mode and credential stay, and so does the marker, for the version that wrote it.
        let dir = tempfile::TempDir::new().unwrap();
        write_config_atomic(
            dir.path(),
            &DesktopConfig {
                mode: "follower".to_owned(),
                upstream_url: NEW.to_owned(),
                first_run_complete: true,
                ..DesktopConfig::default()
            },
        )
        .unwrap();
        let legacy = dir.path().join(".upstream_enrolment_key");
        std::fs::write(&legacy, ["legacy", "enrol", "value"].join("-")).unwrap();
        let _ = pairing_owner_id(dir.path());
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        cfg.pairing_revision = "rev-carry".to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();
        let before = std::fs::read(dir.path().join(CONFIG_FILE)).unwrap();
        for _ in 0..2 {
            let (res, _) = start(dir.path(), None);
            let err = res.expect_err("a 1.x folder is refused");
            assert!(err.contains("Desktop 1.x"), "{err}");
            assert_eq!(std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(), before);
            assert!(legacy.exists());
            assert!(read_pairing_file(dir.path()).unwrap().is_none());
        }

        // An unreadable client ID: the start fails and both files are left as they were.
        let (dir, owner) = stopped_join();
        let id_file = dir.path().join("data").join(".client_id");
        std::fs::remove_file(&id_file).unwrap();
        std::fs::create_dir(&id_file).unwrap();
        let config_before = std::fs::read(dir.path().join(CONFIG_FILE)).unwrap();
        let pairing_before = std::fs::read(dir.path().join(PAIRING_FILE)).unwrap();
        let (res, _) = start(dir.path(), Some(staged("rev-new", &owner)));
        assert!(res.is_err(), "an unreadable client ID must fail closed");
        assert_eq!(
            std::fs::read(dir.path().join(CONFIG_FILE)).unwrap(),
            config_before
        );
        assert_eq!(
            std::fs::read(dir.path().join(PAIRING_FILE)).unwrap(),
            pairing_before
        );
    }

    /// A save that joins or leaves removes the old pairing files before it changes
    /// `config.json`. So the next start can complete a change that stopped in between, and
    /// when a file cannot be removed nothing has changed.
    #[test]
    fn old_pairing_files_never_block_a_start_after_a_stopped_save() {
        use cashpilot_desktop_runtime::config::LEGACY_1X_FILES;
        const OLD: &str = "https://old-hub.example.test:8443";
        const NEW: &str = "https://new-hub.example.test:8443";
        for (server, key, left) in [(NEW, "enr-new", false), ("", "", true)] {
            for removable in [true, false] {
                let case = format!("left {left}, removable {removable}");
                let dir = tempfile::TempDir::new().unwrap();
                let mut cfg = seed_pairing(dir.path(), "rev-old", OLD, false);
                assert!(!pairing_owner_id(dir.path()).is_empty());
                for name in LEGACY_1X_FILES {
                    let path = dir.path().join(name);
                    if removable {
                        std::fs::write(path, "leftover").unwrap();
                    } else {
                        std::fs::create_dir_all(path.join("kept")).unwrap();
                    }
                }
                let (engines, kc, _) = test_engines();
                let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
                // It ends like a process that stops right before it writes pairing.json.
                let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    publish_pairing_locked_with(
                        dir.path(),
                        &KeychainBackendAdapter(kc.as_ref()),
                        &Ok(None),
                        false,
                        &mut cfg,
                        "rev-old",
                        server,
                        key,
                        "",
                        left,
                        |_path, _bytes| panic!("stopped"),
                    )
                }));
                let started = app.startup(StartupOptions::new(dir.path())).map(|_| ());
                assert_eq!(started, Ok(()), "{case}");
                let (cfg, _) = load_config(dir.path()).unwrap();
                let pairing = read_pairing_file(dir.path()).unwrap().unwrap();
                assert_eq!(cfg.pairing_revision, pairing.revision, "{case}");
                assert_eq!(cfg.upstream_url, pairing.server_url, "{case}");
                if removable {
                    assert!(saved.is_err(), "{case}");
                    assert_ne!(pairing.revision, "rev-old", "{case}");
                    assert_eq!(pairing.server_url, server, "{case}");
                } else {
                    assert!(saved.unwrap().is_err(), "{case}");
                    assert_eq!(pairing.revision, "rev-old", "{case}");
                    assert_eq!(pairing.server_url, OLD, "{case}");
                }
            }
        }
    }

    /// Both pairing.json writers (a publication, and the recovery that completes an
    /// interrupted Leave) write Go's compact `json.Marshal` bytes (`pairing.go:278`).
    #[test]
    fn pairing_json_is_written_compact_as_go_writes_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let kc = SharedSlots::default();
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        let url = "https://hub.example.test:8443";
        let rev = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            url,
            "enr-1",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join(PAIRING_FILE)).unwrap(),
            format!(r#"{{"revision":"{rev}","serverUrl":"{url}","alternate":true}}"#)
        );

        // A Leave that stopped after its marker: the recovery completes it.
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        cfg.pairing_revision = "rev-left".to_owned();
        cfg.upstream_url.clear();
        cfg.mode = "lead".to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();
        complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join(PAIRING_FILE)).unwrap(),
            r#"{"revision":"rev-left","serverUrl":""}"#
        );
    }

    /// An enroller that commits a pairing (as a real one will), then makes the data
    /// folder refuse new files, so the remaining settings cannot be saved.
    #[cfg(unix)]
    struct CommittingEnroller {
        dir: std::path::PathBuf,
        kc: Arc<FakeKeychain>,
        lock_folder: bool,
        concurrent_worker: Option<&'static str>,
    }

    #[cfg(unix)]
    impl crate::traits::PairingEnroller for CommittingEnroller {
        fn enrol<'a>(
            &'a self,
            req: &'a JoinRequest,
            current: Option<&'a Pairing>,
            _worker: Option<&'a str>,
            _cancel: CancellationToken,
        ) -> crate::traits::BoxFuture<
            'a,
            Result<crate::traits::JoinResult, crate::traits::PairingError>,
        > {
            Box::pin(async move {
                use std::os::unix::fs::PermissionsExt;
                let backend = KeychainBackendAdapter(self.kc.as_ref());
                let revision = with_config_lock(&self.dir, || {
                    let (mut cfg, _) = load_config(&self.dir)?;
                    let expected = current.map(|p| p.revision.clone()).unwrap_or_default();
                    publish_pairing_locked_with(
                        &self.dir,
                        &backend,
                        &Ok(None),
                        false,
                        &mut cfg,
                        &expected,
                        &req.url,
                        &req.key,
                        "wk-enrolled",
                        false,
                        write_file_atomic,
                    )
                })
                .map_err(crate::traits::PairingError::Failed)?;
                if self.lock_folder {
                    std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o500))
                        .unwrap();
                }
                if let Some(other_worker) = self.concurrent_worker {
                    // A second enrolment for the same server commits after this one.
                    with_config_lock(&self.dir, || {
                        let (mut cfg, _) = load_config(&self.dir)?;
                        let current = read_pairing_file(&self.dir)?.map(|p| p.revision);
                        publish_pairing_locked_with(
                            &self.dir,
                            &backend,
                            &Ok(None),
                            false,
                            &mut cfg,
                            &current.unwrap_or_default(),
                            &req.url,
                            "en-other",
                            other_worker,
                            false,
                            write_file_atomic,
                        )
                    })
                    .map_err(crate::traits::PairingError::Failed)?;
                }
                Ok(crate::traits::JoinResult {
                    ok: true,
                    revision,
                    ..Default::default()
                })
            })
        }
    }

    /// When an enroller has committed the pairing but the other settings fail to save,
    /// the app installs the committed config instead of keeping the old generation.
    #[cfg(unix)]
    #[tokio::test]
    async fn r3_enrolment_committed_before_a_settings_failure_is_installed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        // Skip where folder permissions do not bind (root).
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let bound = std::fs::write(dir.path().join("probe"), b"x").is_err();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        if !bound {
            return;
        }
        let (mut engines, kc, _) = test_engines();
        engines.pairing = Arc::new(CommittingEnroller {
            dir: dir.path().to_path_buf(),
            kc: Arc::clone(&kc),
            lock_folder: true,
            concurrent_worker: None,
        });
        let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let mut vals = BTreeMap::new();
        vals.insert(
            "upstreamUrl".to_owned(),
            "https://hub.example.test:8443".to_owned(),
        );
        vals.insert("upstreamKey".to_owned(), "en-join".to_owned());
        vals.insert("collectIntervalMinutes".to_owned(), "15".to_owned());
        let res = app.save_settings(&vals).await;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

        let err = res.expect_err("the other settings could not be saved");
        assert!(err.contains("pairing change was saved"), "{err}");
        let (on_disk, _) = load_config(dir.path()).unwrap();
        let live = live_config(&app);
        assert!(!on_disk.pairing_revision.is_empty());
        assert_eq!(live.pairing_revision, on_disk.pairing_revision);
        assert_eq!(live.upstream_url, "https://hub.example.test:8443");
    }

    /// A second enrolment for the same server commits before the first caller checks
    /// its own. The first caller must not take that pairing as its success.
    #[cfg(unix)]
    #[tokio::test]
    async fn r6_enrolment_success_needs_its_own_commit_receipt() {
        let dir = tempfile::TempDir::new().unwrap();
        let (mut engines, kc, _) = test_engines();
        engines.pairing = Arc::new(CommittingEnroller {
            dir: dir.path().to_path_buf(),
            kc: Arc::clone(&kc),
            lock_folder: false,
            concurrent_worker: Some("wk-other"),
        });
        let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let mut vals = BTreeMap::new();
        vals.insert(
            "upstreamUrl".to_owned(),
            "https://hub.example.test:8443".to_owned(),
        );
        vals.insert("upstreamKey".to_owned(), "en-join".to_owned());
        let err = app
            .save_settings(&vals)
            .await
            .expect_err("another enrolment's pairing was taken as this one's");
        assert!(err.contains("no matching pairing was published"), "{err}");
    }

    /// Quit while a save waits for the account lock another data folder holds: the wait
    /// stops on cancellation, so shutdown is not held behind the commit gate.
    #[test]
    fn r6_quit_is_not_blocked_by_an_account_lock_wait() {
        let dir = tempfile::TempDir::new().unwrap();
        let locks = tempfile::TempDir::new().unwrap();
        let lock_path = locks.path().join("k.lock");
        let (engines, kc, _) = test_engines();
        kc.set_account_lock_path(Some(lock_path.clone()));
        let app = Arc::new(DesktopApp::new(
            engines,
            Arc::new(crate::events::NoopEventSink),
        ));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let holder = lock_account_keychain(&Ok(Some(lock_path))).unwrap();
        let saver = Arc::clone(&app);
        let save = std::thread::spawn(move || {
            let mut vals = BTreeMap::new();
            vals.insert(
                "upstreamUrl".to_owned(),
                "https://hub.example.test:8443".to_owned(),
            );
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(saver.save_settings(&vals))
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        let quitter = Arc::clone(&app);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(quitter.shutdown());
        });
        let quit = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(holder);
        assert!(quit.is_ok(), "Quit waited for the account lock");
        assert!(save.join().unwrap().is_err(), "the save was not stopped");
    }

    /// Recovery reads a fallback file with the bounded secret reader: a FIFO in its
    /// place counts as unreadable (holding the revision) instead of blocking startup.
    #[cfg(unix)]
    #[test]
    fn r6_recovery_never_blocks_on_a_fifo_fallback() {
        let dir = tempfile::TempDir::new().unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(dir.path().join(FALLBACK_PAIRING))
            .status()
            .unwrap();
        assert!(made.success());
        let kc = SharedSlots::default();
        let path = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(slot_holds_revision(&kc, &path, false, "rev-1"));
        });
        let held = rx.recv_timeout(std::time::Duration::from_secs(3));
        if held.is_err() {
            // Release the blocked reader so the test process can exit.
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .open(dir.path().join(FALLBACK_PAIRING));
        }
        assert_eq!(
            held,
            Ok(true),
            "the fallback read blocked or counted as missing"
        );
    }

    fn copy_tree(from: &Path, to: &Path) {
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let dest = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                std::fs::create_dir_all(&dest).unwrap();
                copy_tree(&entry.path(), &dest);
            } else {
                std::fs::copy(entry.path(), &dest).unwrap();
            }
        }
    }

    /// A copy of a joined data folder keeps its client ID file. Leaving from the copy
    /// must not delete the original folder's shared credential.
    #[test]
    fn r6_a_copied_folder_never_retires_the_original_credential() {
        let kc = SharedSlots::default();
        let dir_a = tempfile::TempDir::new().unwrap();
        let mut cfg_a = fresh_lead(dir_a.path());
        let rev_a = publish_pairing_locked_with(
            dir_a.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg_a,
            "",
            "https://a.example.test:8443",
            "",
            "wk-a",
            false,
            write_file_atomic,
        )
        .unwrap();
        let dir_b = tempfile::TempDir::new().unwrap();
        copy_tree(dir_a.path(), dir_b.path());
        let (mut cfg_b, _) = load_config(dir_b.path()).unwrap();
        publish_pairing_locked_with(
            dir_b.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg_b,
            &rev_a,
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .unwrap();
        let (_, cred_a) = read_pairing(dir_a.path(), &kc).unwrap().unwrap();
        assert_eq!(
            cred_a
                .expect("the copy's Leave deleted the original credential")
                .worker,
            "wk-a"
        );
    }

    /// A publication whose config marker cannot be written leaves the shared entry as
    /// it found it, so another fresh folder can still use the slot.
    #[test]
    fn r6_a_failed_marker_write_rolls_back_the_shared_entry() {
        let kc = SharedSlots::default();
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = fresh_lead(dir.path());
        let config = dir.path().join("config.json");
        let _ = std::fs::remove_file(&config);
        std::fs::create_dir_all(config.join("blocker")).unwrap();
        let res = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "https://a.example.test:8443",
            "en-key",
            "",
            false,
            write_file_atomic,
        );
        assert!(res.is_err(), "the marker write was expected to fail");
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT),
            None,
            "the staged entry stayed"
        );
        assert_eq!(kc.entry(ACCOUNT_PAIRING), None);
    }

    /// One publication from `dir` through the shared keychain `kc`.
    fn publish_from(
        dir: &Path,
        kc: &dyn cashpilot_desktop_runtime::keychain::KeychainBackend,
        expected: &str,
        server: &str,
        worker: &str,
    ) -> Result<String, String> {
        let (mut cfg, _) = load_config(dir).unwrap();
        publish_pairing_locked_with(
            dir,
            kc,
            &Ok(None),
            false,
            &mut cfg,
            expected,
            server,
            "",
            worker,
            false,
            write_file_atomic,
        )
    }

    /// A data folder restored from a backup to the same path is a new directory on
    /// disk. It still owns its credentials: the next publications alternate between
    /// both slots without refusing either.
    #[test]
    fn r6c_a_restored_folder_keeps_publishing() {
        let parent = tempfile::TempDir::new().unwrap();
        let dir = parent.path().join("data");
        std::fs::create_dir_all(&dir).unwrap();
        fresh_lead(&dir);
        let kc = SharedSlots::default();
        let rev1 = publish_from(&dir, &kc, "", "https://a.example.test:8443", "wk-1").unwrap();
        // Back up, delete, and restore the folder in place.
        let backup = parent.path().join("backup");
        std::fs::create_dir_all(&backup).unwrap();
        copy_tree(&dir, &backup);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::rename(&backup, &dir).unwrap();
        let rev2 = publish_from(&dir, &kc, &rev1, "https://a.example.test:8443", "wk-2")
            .expect("the first publication after the restore");
        let rev3 = publish_from(&dir, &kc, &rev2, "https://a.example.test:8443", "wk-3")
            .expect("the second publication after the restore was refused");
        let (p, cred) = read_pairing(&dir, &kc).unwrap().unwrap();
        assert_eq!(p.revision, rev3);
        assert_eq!(cred.expect("credential").worker, "wk-3");
    }

    /// #1460: the file of an earlier pairing is not this pairing's credential.
    #[test]
    fn a_fallback_of_another_revision_is_not_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let dir = dir.path();
        seed_pairing(dir, "rev-new", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir);
        let file = dir.join(FALLBACK_PAIRING);
        let kc = SharedSlots::default();
        std::fs::write(
            &file,
            r14_tagged_credential("rev-old", "wk-old", "", &owner),
        )
        .unwrap();
        assert!(
            read_pairing_owned_with_backend(dir, &kc)
                .unwrap()
                .unwrap()
                .1
                .is_none()
        );
        std::fs::write(
            &file,
            r14_tagged_credential("rev-new", "wk-new", "", &owner),
        )
        .unwrap();
        let read = read_pairing_owned_with_backend(dir, &kc)
            .unwrap()
            .unwrap()
            .1;
        assert_eq!(read.expect("this pairing's file").worker, "wk-new");
    }

    /// #1460: the file goes with a folder that moves, still tagged with the old path. It is
    /// read once nothing with this folder's ID is at that path, and not before.
    #[test]
    fn a_moved_folder_still_reads_its_fallback() {
        let parent = tempfile::TempDir::new().unwrap();
        let old = parent.path().join("old");
        std::fs::create_dir_all(&old).unwrap();
        seed_pairing(&old, "rev-1", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(&old);
        std::fs::write(
            old.join(FALLBACK_PAIRING),
            r14_tagged_credential("rev-1", "wk-1", "", &owner),
        )
        .unwrap();
        let new = parent.path().join("new");
        std::fs::create_dir(&new).unwrap();
        copy_tree(&old, &new);
        let kc = SharedSlots::default();
        let read = || {
            read_pairing_owned_with_backend(&new, &kc)
                .unwrap()
                .unwrap()
                .1
        };
        assert!(read().is_none(), "a copy read the original's credential");
        std::fs::remove_dir_all(&old).unwrap();
        assert_eq!(read().expect("the moved folder's file").worker, "wk-1");
    }

    /// #1460: a worker key issued after the join is saved only in this folder's file, so that
    /// file wins over this folder's shared entry, as in `PairingStore`. Another folder's file,
    /// or one that cannot be read, does not.
    #[test]
    fn a_newer_worker_key_in_the_file_wins_over_the_own_shared_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let dir = dir.path();
        seed_pairing(dir, "rev-1", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir);
        let shared = r14_tagged_credential("rev-1", "wk-shared", "", &owner);
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &shared);
        for (file, worker) in [
            (
                r14_tagged_credential("rev-1", "wk-file", "", &owner),
                "wk-file",
            ),
            (r14_tagged_credential("rev-1", "", "", &owner), "wk-shared"),
            (
                r14_tagged_credential("rev-0", "wk-file", "", &owner),
                "wk-shared",
            ),
            (
                r14_tagged_credential("rev-1", "wk-file", "", "id@/x"),
                "wk-shared",
            ),
            ("{not-json".to_owned(), "wk-shared"),
        ] {
            std::fs::write(dir.join(FALLBACK_PAIRING), &file).unwrap();
            let read = read_pairing_owned_with_backend(dir, &kc)
                .unwrap()
                .unwrap()
                .1;
            assert_eq!(read.expect("credential").worker, worker, "{file}");
        }
    }

    /// #1460: a replacement that stopped after the config marker records the slot it leaves,
    /// so a keychain that refuses the deletion now is asked again at the next start.
    #[test]
    fn an_interrupted_replacement_records_the_old_slot_until_it_is_deleted() {
        struct NoDelete<'a>(&'a SharedSlots);
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for NoDelete<'_> {
            fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
                self.0.get(service, account)
            }
            fn set(&self, service: &str, account: &str, s: &Secret) -> Result<(), KeychainError> {
                self.0.set(service, account, s)
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Err(KeychainError::LockedOrDenied("locked".to_owned()))
            }
            fn is_always_present(&self) -> bool {
                true
            }
        }
        let dir = tempfile::TempDir::new().unwrap();
        let dir = dir.path();
        let mut cfg = seed_pairing(dir, "rev-old", "https://a.example.test:8443", false);
        cfg.pairing_revision = "rev-new".to_owned();
        cfg.upstream_url = "https://b.example.test:8443".to_owned();
        save_config(dir, &cfg).unwrap();
        let owner = pairing_owner_id(dir);
        let old = r14_tagged_credential("rev-old", "wk-old", "", &owner);
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &old);
        let new = Secret::new(r14_tagged_credential("rev-new", "wk-new", "", &owner));
        cashpilot_desktop_runtime::keychain::KeychainBackend::set(
            &kc,
            KEYRING_SERVICE,
            ACCOUNT_PAIRING_ALT,
            &new,
        )
        .unwrap();

        complete_interrupted_publication_locked(dir, &NoDelete(&kc), &Ok(None), false).unwrap();
        let live = read_pairing_file(dir).unwrap().unwrap();
        assert_eq!(live.revision, "rev-new", "the replacement completed");
        let records = read_owned_retire_markers(dir).unwrap();
        assert_eq!(records.len(), 1, "the old slot is not recorded");
        assert_eq!(records[0].account, ACCOUNT_PAIRING);
        assert_eq!(records[0].revision, "rev-old");
        assert_eq!(records[0].owner, owner);

        complete_interrupted_publication_locked(dir, &kc, &Ok(None), false).unwrap();
        assert_eq!(kc.entry(ACCOUNT_PAIRING), None, "the old key stayed");
        assert!(read_owned_retire_markers(dir).unwrap().is_empty());
        assert!(kc.entry(ACCOUNT_PAIRING_ALT).is_some());
    }

    /// #1460: what does not parse in a shared slot is no credential to retire, so the record
    /// that waited for it goes. The slot itself is not touched.
    #[test]
    fn a_record_does_not_wait_for_a_slot_that_holds_no_credential() {
        let dir = tempfile::TempDir::new().unwrap();
        let dir = dir.path();
        seed_pairing(dir, "rev-new", "", true);
        let record = PendingOwnedRetire {
            account: ACCOUNT_PAIRING.to_owned(),
            fallback: FALLBACK_PAIRING.to_owned(),
            revision: "rev-old".to_owned(),
            owner: pairing_owner_id(dir),
            check_legacy_notice: true,
        };
        write_owned_retire_markers(dir, &[record]).unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING, "{not-json");
        complete_interrupted_publication_locked(dir, &kc, &Ok(None), false).unwrap();
        assert!(read_owned_retire_markers(dir).unwrap().is_empty());
        assert_eq!(kc.entry(ACCOUNT_PAIRING).as_deref(), Some("{not-json"));
    }

    /// #1460: a copy of the folder keeps the original's record and says nothing, because the
    /// original says it. Once the original is gone the copy says it, once.
    #[test]
    fn a_copy_says_the_notice_of_the_original_only_once_the_original_is_gone() {
        let parent = tempfile::TempDir::new().unwrap();
        let old = parent.path().join("old");
        std::fs::create_dir_all(&old).unwrap();
        seed_pairing(&old, "rev-new", "", true);
        let record = PendingOwnedRetire {
            account: ACCOUNT_PAIRING.to_owned(),
            fallback: FALLBACK_PAIRING.to_owned(),
            revision: "rev-go".to_owned(),
            owner: pairing_owner_id(&old),
            check_legacy_notice: true,
        };
        write_owned_retire_markers(&old, &[record]).unwrap();
        let copy = parent.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        copy_tree(&old, &copy);
        let untagged = r#"{"revision":"rev-go","worker":"wk-go","enrolment":""}"#;
        let kc = SharedSlots::with(ACCOUNT_PAIRING, untagged);
        let said = |dir: &Path| {
            complete_interrupted_publication_locked(dir, &kc, &Ok(None), false)
                .unwrap()
                .and_then(|done| done.legacy_notice)
                .is_some()
        };
        assert!(!said(&copy), "the copy spoke for the original");
        assert_eq!(read_owned_retire_markers(&copy).unwrap().len(), 1);
        assert!(said(&old), "the original said nothing");
        std::fs::remove_dir_all(&old).unwrap();
        assert!(said(&copy), "nobody is left to say it");
        assert!(!said(&copy), "said twice");
    }

    /// A data folder moved to another path reclaims the credential it left under its
    /// old path: the old folder is gone, so no other folder can own it.
    #[test]
    fn r6c_a_moved_folder_reclaims_its_old_credential() {
        let parent = tempfile::TempDir::new().unwrap();
        let old = parent.path().join("old");
        std::fs::create_dir_all(&old).unwrap();
        fresh_lead(&old);
        let kc = SharedSlots::default();
        let rev1 = publish_from(&old, &kc, "", "https://a.example.test:8443", "wk-1").unwrap();
        let new = parent.path().join("new");
        std::fs::rename(&old, &new).unwrap();
        let rev2 = publish_from(&new, &kc, &rev1, "https://a.example.test:8443", "wk-2")
            .expect("the first publication after the move");
        let rev3 = publish_from(&new, &kc, &rev2, "https://a.example.test:8443", "wk-3")
            .expect("the second publication after the move was refused");
        let (p, cred) = read_pairing(&new, &kc).unwrap().unwrap();
        assert_eq!(p.revision, rev3);
        assert_eq!(cred.expect("credential").worker, "wk-3");
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING),
            None,
            "the credential under the old path stayed"
        );
    }

    /// A copy of a joined data folder, with the original still in place, never
    /// replaces or deletes the original's shared credential, however often it publishes.
    #[test]
    fn r6c_a_live_copy_never_takes_the_originals_slot() {
        let parent = tempfile::TempDir::new().unwrap();
        let orig = parent.path().join("orig");
        let copy = parent.path().join("copy");
        std::fs::create_dir_all(&orig).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        fresh_lead(&orig);
        let kc = SharedSlots::default();
        let rev_a = publish_from(&orig, &kc, "", "https://a.example.test:8443", "wk-a").unwrap();
        copy_tree(&orig, &copy);
        let rev_b = publish_from(&copy, &kc, &rev_a, "https://b.example.test:8443", "wk-b")
            .expect("the copy's first publication uses the free slot");
        let err = publish_from(&copy, &kc, &rev_b, "https://b.example.test:8443", "wk-b2")
            .expect_err("the copy replaced the original's credential");
        assert!(err.contains("not proven to belong"), "{err}");
        let (_, cred_a) = read_pairing(&orig, &kc).unwrap().unwrap();
        assert_eq!(cred_a.expect("original credential").worker, "wk-a");
    }

    /// A publication whose pairing.json write fails, with config.json restored, puts
    /// the shared entry back as it found it.
    #[test]
    fn r6c_a_failed_pairing_write_rolls_back_the_shared_entry() {
        let kc = SharedSlots::default();
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = fresh_lead(dir.path());
        let res = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "https://a.example.test:8443",
            "en-key",
            "",
            false,
            |_, _| Err("disk full".to_owned()),
        );
        assert!(res.is_err(), "the pairing write was expected to fail");
        let (on_disk, _) = load_config(dir.path()).unwrap();
        assert_eq!(on_disk.pairing_revision, "", "config.json was not restored");
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT),
            None,
            "the staged entry stayed"
        );
    }

    /// Fails a read of the shared entry that directly follows another read, the way a
    /// transient keychain error between two reads would.
    struct FlakyRereads {
        inner: SharedSlots,
        last_was_get: Mutex<bool>,
    }

    impl cashpilot_desktop_runtime::keychain::KeychainBackend for FlakyRereads {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            let mut last = self.last_was_get.lock().unwrap();
            if *last {
                *last = false;
                return Err(KeychainError::LockedOrDenied("transient".to_owned()));
            }
            *last = true;
            self.inner.get(service, account)
        }
        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            *self.last_was_get.lock().unwrap() = false;
            self.inner.set(service, account, value)
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            *self.last_was_get.lock().unwrap() = false;
            self.inner.delete(service, account)
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    /// The rollback restores the entry the ownership check read, so a transient error
    /// on a second read never turns the rollback into a delete.
    #[test]
    fn r6c_rollback_restores_the_entry_the_ownership_check_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-old", "https://a.example.test:8443", false);
        let prev = serde_json::json!({
            "revision": "rev-old",
            "worker": "wk-x",
            "enrolment": "en-x",
            "owner": pairing_owner_id(dir.path()),
        })
        .to_string();
        let kc = FlakyRereads {
            inner: SharedSlots::with(ACCOUNT_PAIRING_ALT, &prev),
            last_was_get: Mutex::new(false),
        };
        let config = dir.path().join("config.json");
        let _ = std::fs::remove_file(&config);
        std::fs::create_dir_all(config.join("blocker")).unwrap();
        let res = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-old",
            "https://a.example.test:8443",
            "en-key",
            "",
            false,
            write_file_atomic,
        );
        assert!(res.is_err(), "the marker write was expected to fail");
        assert_eq!(
            kc.inner.entry(ACCOUNT_PAIRING_ALT),
            Some(prev),
            "the rollback did not restore the previous entry"
        );
    }

    /// A crash between the shared keychain write and the config marker, or a rollback
    /// whose delete fails, leaves a durable staging marker on disk. Startup recovery
    /// removes the uncommitted shared entry and frees the slot for another folder.
    #[test]
    fn r7_crash_before_marker_and_failed_rollback_recover_staged_slot() {
        // Case 1: simulated crash right after write_secret, before config.json marker.
        let kc = SharedSlots::default();
        let dir_a = tempfile::TempDir::new().unwrap();
        let mut cfg_a = fresh_lead(dir_a.path());
        AFTER_SHARED_SLOT_WRITE.with(|h| {
            *h.borrow_mut() = Some(Box::new(|| panic!("simulated crash before config marker")));
        });
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = publish_pairing_locked_with(
                dir_a.path(),
                &kc,
                &Ok(None),
                false,
                &mut cfg_a,
                "",
                "https://a.example.test:8443",
                "",
                "",
                false,
                write_file_atomic,
            );
        }));
        AFTER_SHARED_SLOT_WRITE.with(|h| {
            let _ = h.borrow_mut().take();
        });
        assert!(crashed.is_err(), "crash hook should have panicked");
        assert!(
            kc.entry(ACCOUNT_PAIRING_ALT).is_some(),
            "staged shared entry should exist before recovery"
        );
        assert!(
            dir_a.path().join(STAGED_PAIRING_FILE).exists(),
            "durable staging marker should exist after crash"
        );

        complete_interrupted_publication_locked(dir_a.path(), &kc, &Ok(None), false).unwrap();
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT),
            None,
            "startup recovery must clear the uncommitted staged entry after a crash"
        );
        assert!(
            !dir_a.path().join(STAGED_PAIRING_FILE).exists(),
            "staging marker must be cleared after recovery"
        );

        let dir_b = tempfile::TempDir::new().unwrap();
        let mut cfg_b = fresh_lead(dir_b.path());
        publish_pairing_locked_with(
            dir_b.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg_b,
            "",
            "https://b.example.test:8443",
            "",
            "",
            false,
            write_file_atomic,
        )
        .expect("another fresh folder must be able to use the recovered slot");

        // Case 2: marker write fails AND rollback delete fails; startup recovery retries.
        struct FailFirstDelete {
            inner: SharedSlots,
            fail_delete: AtomicBool,
        }
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for FailFirstDelete {
            fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
                self.inner.get(service, account)
            }
            fn set(
                &self,
                service: &str,
                account: &str,
                value: &Secret,
            ) -> Result<(), KeychainError> {
                self.inner.set(service, account, value)
            }
            fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
                if self.fail_delete.swap(false, Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable(
                        "transient delete failure".to_owned(),
                    ));
                }
                self.inner.delete(service, account)
            }
            fn is_always_present(&self) -> bool {
                true
            }
        }

        let kc2 = FailFirstDelete {
            inner: SharedSlots::default(),
            fail_delete: AtomicBool::new(true),
        };
        let dir_c = tempfile::TempDir::new().unwrap();
        let mut cfg_c = fresh_lead(dir_c.path());
        let config_path = dir_c.path().join(CONFIG_FILE);
        std::fs::remove_file(&config_path).unwrap();
        std::fs::create_dir_all(config_path.join("blocker")).unwrap();

        let err = publish_pairing_locked_with(
            dir_c.path(),
            &kc2,
            &Ok(None),
            false,
            &mut cfg_c,
            "",
            "https://c.example.test:8443",
            "",
            "",
            false,
            write_file_atomic,
        )
        .unwrap_err();
        assert!(!err.is_empty());
        assert!(
            kc2.inner.entry(ACCOUNT_PAIRING_ALT).is_some(),
            "failed rollback leaves staged entry until startup recovery"
        );
        assert!(
            dir_c.path().join(STAGED_PAIRING_FILE).exists(),
            "failed rollback must keep the staging marker for startup recovery"
        );

        std::fs::remove_dir_all(&config_path).unwrap();
        fresh_lead(dir_c.path());
        complete_interrupted_publication_locked(dir_c.path(), &kc2, &Ok(None), false).unwrap();
        assert_eq!(
            kc2.inner.entry(ACCOUNT_PAIRING_ALT),
            None,
            "startup recovery must clear the staged entry after a failed rollback"
        );
        assert!(!dir_c.path().join(STAGED_PAIRING_FILE).exists());
    }

    /// Staged-slot recovery never touches a shared entry whose owner tag or revision
    /// does not match the folder's own uncommitted staged marker.
    #[test]
    fn r7_staged_recovery_hands_off_on_tag_or_revision_mismatch() {
        let dir_a = tempfile::TempDir::new().unwrap();
        fresh_lead(dir_a.path());
        let owner_a = pairing_owner_id(dir_a.path());

        let dir_b = tempfile::TempDir::new().unwrap();
        fresh_lead(dir_b.path());
        let owner_b = pairing_owner_id(dir_b.path());

        // 1. Tag mismatch (another folder's credential with the same revision).
        let other_folder_cred = serde_json::json!({
            "revision": "rev-staged",
            "worker": "wk-b",
            "enrolment": "",
            "owner": owner_b,
        })
        .to_string();
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &other_folder_cred);
        write_staged_marker(dir_a.path(), ACCOUNT_PAIRING_ALT, "rev-staged", &owner_a).unwrap();
        complete_interrupted_publication_locked(dir_a.path(), &kc, &Ok(None), false).unwrap();
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT),
            Some(other_folder_cred),
            "recovery must not delete another folder's credential on tag mismatch"
        );
        assert!(!dir_a.path().join(STAGED_PAIRING_FILE).exists());

        // 2. Revision mismatch (same folder's different revision).
        let other_rev_cred = serde_json::json!({
            "revision": "rev-other",
            "worker": "wk-a",
            "enrolment": "",
            "owner": owner_a,
        })
        .to_string();
        let kc_rev = SharedSlots::with(ACCOUNT_PAIRING_ALT, &other_rev_cred);
        write_staged_marker(dir_a.path(), ACCOUNT_PAIRING_ALT, "rev-staged", &owner_a).unwrap();
        complete_interrupted_publication_locked(dir_a.path(), &kc_rev, &Ok(None), false).unwrap();
        assert_eq!(
            kc_rev.entry(ACCOUNT_PAIRING_ALT),
            Some(other_rev_cred),
            "recovery must not delete a credential with a different revision"
        );
        assert!(!dir_a.path().join(STAGED_PAIRING_FILE).exists());

        // 3. Untagged legacy credential with the same revision.
        let untagged = untagged_credential("rev-staged");
        let kc_legacy = SharedSlots::with(ACCOUNT_PAIRING_ALT, &untagged);
        write_staged_marker(dir_a.path(), ACCOUNT_PAIRING_ALT, "rev-staged", &owner_a).unwrap();
        complete_interrupted_publication_locked(dir_a.path(), &kc_legacy, &Ok(None), false)
            .unwrap();
        assert_eq!(
            kc_legacy.entry(ACCOUNT_PAIRING_ALT),
            Some(untagged),
            "recovery must not delete an untagged credential"
        );
        assert!(!dir_a.path().join(STAGED_PAIRING_FILE).exists());
    }

    /// A folder whose own owner tag cannot be read (a damaged client ID file) proves
    /// no shared entry its own: it never writes an untagged shared entry, and never
    /// deletes one because its revision matches. Its credential goes to its own
    /// fallback file.
    #[test]
    fn r6c_an_unreadable_local_owner_never_mutates_a_shared_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        // Folder state: paired on the primary slot at rev-old, while a tagged shared
        // entry sits in the keychain (an untagged matching Go-era entry is instead
        // refused fail-closed in `r9_owner_unknown_refuses_to_strand_untagged_go_entry`).
        seed_pairing(dir.path(), "rev-old", "https://a.example.test:8443", false);
        let tagged = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-old",
            worker: "wk-old",
            enrolment: "",
            owner: "other-id@/other/folder",
        })
        .unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &tagged);
        let id_file = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path());
        std::fs::create_dir_all(id_file.parent().unwrap()).unwrap();
        std::fs::write(&id_file, "not json").unwrap();
        assert_eq!(pairing_owner_id(dir.path()), "");

        let rev = publish_from(
            dir.path(),
            &kc,
            "rev-old",
            "https://a.example.test:8443",
            "wk-new",
        )
        .expect("the publication goes to the fallback file");
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT),
            None,
            "an untagged shared entry was written"
        );
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING),
            Some(tagged),
            "the shared entry was deleted by revision"
        );
        let (p, cred) = read_pairing(dir.path(), &kc).unwrap().unwrap();
        assert_eq!(p.revision, rev);
        assert_eq!(cred.expect("credential").worker, "wk-new");
    }

    /// A newer unrelated save delivers its effects before an older committed Leave.
    /// The Leave's firewall retirement still runs, guarded by the Leave's revision.
    #[tokio::test]
    async fn r6_a_newer_save_never_drops_a_leave_firewall_retirement() {
        let dir = tempfile::TempDir::new().unwrap();
        let firewall = Arc::new(crate::traits::FakeFirewall::new(true));
        let engines = engines_with(
            Arc::new(crate::traits::FakeLanFence::default()),
            Arc::clone(&firewall),
        );
        let app = DesktopApp::new(engines, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();
        let unrelated = crate::settings::SaveSettingsOutcome {
            interval_changed: true,
            ..Default::default()
        };
        app.run_post_save_effects(1_000, "en", dir.path(), &unrelated, 15, None)
            .await;
        let leave = crate::settings::SaveSettingsOutcome {
            pairing_left: true,
            ..Default::default()
        };
        // The Leave's revision is on disk: nothing re-joined since.
        seed_pairing(dir.path(), "rev-left", "", false);
        app.run_post_save_effects(999, "en", dir.path(), &leave, 15, Some("rev-left"))
            .await;
        let calls = firewall.calls();
        assert!(
            calls
                .iter()
                .any(|c| c == "remove_rule:CashPilot.Desktop.ServerCommands:rev=rev-left"),
            "the Leave's firewall retirement was skipped: {calls:?}"
        );
    }

    /// REVIEW repro: folder B is a copy of A taken while A's publication of N was
    /// staged. A then commits N. B's startup recovery must not delete A's live entry.
    #[test]
    fn review_copy_with_staged_marker_never_deletes_the_originals_commit() {
        let dir_a = tempfile::TempDir::new().unwrap();
        seed_pairing(dir_a.path(), "rev-r", "https://a.example.test:8443", false);
        let owner_a = pairing_owner_id(dir_a.path());
        write_staged_marker(dir_a.path(), ACCOUNT_PAIRING_ALT, "rev-n", &owner_a).unwrap();
        let dir_b = tempfile::TempDir::new().unwrap();
        copy_tree(dir_a.path(), dir_b.path());
        // A commits N.
        let a_entry = serde_json::json!({
            "revision": "rev-n", "worker": "wk-a", "enrolment": "en-a", "owner": owner_a,
        })
        .to_string();
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &a_entry);
        seed_pairing(dir_a.path(), "rev-n", "https://a.example.test:8443", true);
        clear_staged_marker(dir_a.path());
        // B starts.
        complete_interrupted_publication_locked(dir_b.path(), &kc, &Ok(None), false).unwrap();
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT),
            Some(a_entry),
            "B's recovery deleted A's committed credential"
        );
        assert!(
            !dir_b.path().join(STAGED_PAIRING_FILE).exists(),
            "B must still clear its own copied staged marker"
        );
    }

    /// REVIEW repro: the second read returns a value that does not parse. `read_pairing`
    /// would report "invalid pairing credential JSON"; the plan must not treat it as a
    /// confirmed absence and publish an empty worker.
    #[test]
    fn review_unparseable_second_read_is_not_confirmed_absence() {
        struct SecondReadGarbage(std::sync::atomic::AtomicUsize);
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for SecondReadGarbage {
            fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(KeychainError::Unavailable("timed out".to_owned()))
                } else {
                    Ok(Secret::new("not json".to_owned()))
                }
            }
            fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
                Ok(())
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Ok(())
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let kc = SecondReadGarbage(std::sync::atomic::AtomicUsize::new(0));
        let plan = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true);
        assert!(
            !matches!(plan, Ok(PairingPlan::Publish { ref worker, left: false, .. }) if worker.is_empty()),
            "an unparseable entry was treated as a confirmed absence"
        );
    }

    /// REVIEW probe: a crash after the commit but before the marker clear leaves the
    /// marker naming the committed revision. Recovery must keep the committed entry.
    #[test]
    fn review_crash_after_commit_before_marker_clear_keeps_commit() {
        let kc = SharedSlots::default();
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = fresh_lead(dir.path());
        let rev = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "https://a.example.test:8443",
            "en-a",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();
        let owner = pairing_owner_id(dir.path());
        write_staged_marker(dir.path(), ACCOUNT_PAIRING_ALT, &rev, &owner).unwrap();
        let before = kc.entry(ACCOUNT_PAIRING_ALT);
        assert!(before.is_some());
        complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT),
            before,
            "committed entry rolled back"
        );
        assert!(!dir.path().join(STAGED_PAIRING_FILE).exists());
        #[cfg(unix)]
        {
            write_staged_marker(dir.path(), ACCOUNT_PAIRING_ALT, "x", &owner).unwrap();
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(STAGED_PAIRING_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "marker mode {mode:o}");
        }
    }

    /// REVIEW r7b repro (m1'): startup of an upgraded folder whose account lock cannot be
    /// taken must still succeed; pairing changes adopt under the lock later.
    #[test]
    fn review_r7b_startup_adoption_lock_failure_is_not_fatal() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(dir.path(), "rev-go", "https://a.example.test:8443", true);
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &untagged_credential("rev-go"));
        let res = complete_interrupted_publication_locked(
            dir.path(),
            &kc,
            &Err("cannot find the folder of this OS account".to_owned()),
            false,
        );
        assert!(res.is_ok(), "startup failed on adoption: {:?}", res.err());
    }

    /// REVIEW r7b probe: Leave is not blocked by an unparseable second read.
    #[test]
    fn review_r7b_unparseable_second_read_does_not_block_leave() {
        struct SecondReadGarbage(std::sync::atomic::AtomicUsize);
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for SecondReadGarbage {
            fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(KeychainError::Unavailable("timed out".to_owned()))
                } else {
                    Ok(Secret::new("not json".to_owned()))
                }
            }
            fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
                Ok(())
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Ok(())
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let kc = SecondReadGarbage(std::sync::atomic::AtomicUsize::new(0));
        let plan = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", true, "", false);
        assert!(
            matches!(plan, Ok(PairingPlan::Publish { left: true, .. })),
            "Leave was blocked: {:?}",
            plan.as_ref().err()
        );
    }

    /// REVIEW r7b probe: an untagged entry whose revision is not this folder's is
    /// never adopted, at startup or on publication.
    #[test]
    fn review_r7b_no_adoption_on_revision_mismatch() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-mine", "https://a.example.test:8443", false);
        let other = untagged_credential("rev-other");
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &other);
        complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert_eq!(kc.entry(ACCOUNT_PAIRING), Some(other.clone()));
        publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-mine",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .unwrap();
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING),
            Some(other),
            "foreign untagged entry touched"
        );
    }

    /// REVIEW r7b documented residual risk (m2'): a copy made before the upgrade starts
    /// first and adopts the Go entry. The original keeps working and its first pairing
    /// change writes the free slot, but it cannot retire or replace the copy-adopted slot,
    /// so its second pairing change is refused until the entry is removed.
    #[test]
    fn review_r7b_original_after_preupgrade_copy_adopted_first() {
        let dir_a = tempfile::TempDir::new().unwrap();
        seed_pairing(dir_a.path(), "rev-go", "https://a.example.test:8443", true);
        let dir_b = tempfile::TempDir::new().unwrap();
        copy_tree(dir_a.path(), dir_b.path());
        let untagged = untagged_credential("rev-go");
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &untagged);
        // Neither copy nor original tags the untagged Go entry on startup.
        complete_interrupted_publication_locked(dir_b.path(), &kc, &Ok(None), false).unwrap();
        complete_interrupted_publication_locked(dir_a.path(), &kc, &Ok(None), false).unwrap();
        let (mut cfg, _) = load_config(dir_a.path()).unwrap();
        let rev1 = publish_pairing_locked_with(
            dir_a.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-go",
            "https://b.example.test:8443",
            "en-b",
            "",
            false,
            write_file_atomic,
        )
        .expect("first change of the original");
        // Second change lands back on the untagged slot and routes to private fallback,
        // keeping the untagged entry byte-identical.
        let rev2 = publish_pairing_locked_with(
            dir_a.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            &rev1,
            "https://c.example.test:8443",
            "en-c",
            "",
            false,
            write_file_atomic,
        )
        .expect("second change on untagged slot must succeed via private fallback");
        assert_ne!(rev2, rev1);
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT).as_deref(),
            Some(untagged.as_str()),
            "untagged Go entry must stay byte-identical"
        );
        // By contrast, a foreign-tagged entry in the target slot is still refused.
        let foreign = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-foreign",
            worker: "wk-foreign",
            enrolment: "",
            owner: &pairing_owner_id(dir_b.path()),
        })
        .unwrap();
        kc.put(ACCOUNT_PAIRING, &foreign);
        let third = publish_pairing_locked_with(
            dir_a.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            &rev2,
            "https://d.example.test:8443",
            "en-d",
            "",
            false,
            write_file_atomic,
        );
        let err = third.expect_err("foreign-tagged entry in target slot must still be refused");
        assert!(
            err.contains("not proven to belong to this data folder"),
            "unexpected refusal reason: {err}"
        );
    }

    /// REVIEW r7c (n1'): on the interrupted-publication recovery path
    /// (`recover_staged_slot_with_lock`), a staged marker copied from another folder must
    /// be cleared locally without deleting that folder's shared keychain entry.
    #[test]
    fn r7c_interrupted_publication_recovery_ignores_foreign_staged_marker() {
        let dir_a = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir_a.path(),
            "rev-b-old",
            "https://a.example.test:8443",
            true,
        );
        let owner_a = pairing_owner_id(dir_a.path());
        write_staged_marker(dir_a.path(), ACCOUNT_PAIRING_ALT, "rev-a-staged", &owner_a).unwrap();

        let dir_b = tempfile::TempDir::new().unwrap();
        copy_tree(dir_a.path(), dir_b.path());
        // Simulate an interrupted publication in B: config.json already moved to rev-b-new
        // while pairing.json still names rev-b-old.
        let (mut cfg_b, _) = load_config(dir_b.path()).unwrap();
        cfg_b.pairing_revision = "rev-b-new".to_owned();
        cfg_b.upstream_url = "https://b.example.test:8443".to_owned();
        write_config_atomic(dir_b.path(), &cfg_b).unwrap();

        let a_entry = serde_json::json!({
            "revision": "rev-a-staged",
            "worker": "wk-a",
            "enrolment": "en-a",
            "owner": owner_a,
        })
        .to_string();
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &a_entry);

        let recovered =
            complete_interrupted_publication_locked(dir_b.path(), &kc, &Ok(None), false).unwrap();
        // The only staged credential is A's, so nothing proves B's join: B rolls back
        // to rev-b-old instead of making rev-b-new live.
        assert!(recovered.is_none(), "an unproven join is not completed");
        assert_eq!(
            read_pairing_file(dir_b.path()).unwrap().unwrap().revision,
            "rev-b-old"
        );
        let (cfg_b, _) = load_config(dir_b.path()).unwrap();
        assert_eq!(
            (cfg_b.pairing_revision.as_str(), cfg_b.upstream_url.as_str()),
            ("rev-b-old", "https://a.example.test:8443")
        );
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT),
            Some(a_entry),
            "B's interrupted-publication recovery deleted A's staged entry"
        );
        assert!(
            !dir_b.path().join(STAGED_PAIRING_FILE).exists(),
            "B must still remove its own copied staged marker"
        );
    }

    /// REVIEW r7c (n2'): a blank/whitespace value returned by the second `backend.get` in
    /// `plan_settings_pairing` counts as absent (matching `read_pairing`), not invalid JSON.
    #[test]
    fn r7c_blank_second_read_counts_as_absent() {
        struct SecondReadBlank(std::sync::atomic::AtomicUsize);
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for SecondReadBlank {
            fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
                if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(KeychainError::Unavailable("timed out".to_owned()))
                } else {
                    Ok(Secret::new("   \n\t ".to_owned()))
                }
            }
            fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
                Ok(())
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Ok(())
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let kc = SecondReadBlank(std::sync::atomic::AtomicUsize::new(0));
        let plan = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true);
        assert!(
            matches!(plan, Ok(PairingPlan::Publish { ref worker, left: false, .. }) if worker.is_empty()),
            "blank second read should count as absent, got err: {:?}",
            plan.as_ref().err()
        );
    }

    /// R8 (PRRT_kwDORwZVOM7FikdR): an interval-only save delivering its effects before an
    /// earlier fleet-port save must not suppress the fleet restart notice.
    #[tokio::test]
    async fn r8_fleet_restart_notice_survives_unrelated_save() {
        let dir = tempfile::TempDir::new().unwrap();
        let events = Arc::new(crate::events::RecordingEventSink::new());
        let app = Arc::new(DesktopApp::new(
            test_engines().0,
            Arc::clone(&events) as Arc<dyn EventSink>,
        ));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let (paused_tx, paused_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *app.test_pause_before_effects.lock().unwrap() = Some((paused_tx, release_rx));

        let app_port = Arc::clone(&app);
        let port_task = tokio::spawn(async move {
            let mut values = BTreeMap::new();
            values.insert("fleetPort".to_owned(), "9899".to_owned());
            app_port.save_settings(&values).await
        });
        paused_rx.await.unwrap();

        // Interval-only save commits and delivers its effects first.
        let mut interval_values = BTreeMap::new();
        interval_values.insert("collectIntervalMinutes".to_owned(), "25".to_owned());
        app.save_settings(&interval_values).await.unwrap();

        // Release the earlier fleet-port save; its restart notice must still fire.
        let _ = release_tx.send(());
        port_task.await.unwrap().unwrap();

        assert!(
            events.events().iter().any(|e| matches!(
                e,
                AppEvent::Notice { scope, .. } if scope == "fleet-api"
            )),
            "fleet-api restart notice was suppressed by an unrelated save"
        );
    }

    /// R8 (PRRT_kwDORwZVOM7FikdX): `plan_settings_pairing` and
    /// `complete_interrupted_publication_locked` must reject a FIFO `pairing.json`
    /// immediately without blocking.
    #[cfg(unix)]
    #[test]
    fn r8_nonblocking_pairing_file_rejects_fifo_in_plan_and_recovery() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = DesktopConfig {
            pairing_revision: "rev-1".to_owned(),
            upstream_url: "https://hub.example.test:8443".to_owned(),
            mode: "follower".to_owned(),
            ..DesktopConfig::default()
        };
        write_config_atomic(dir.path(), &cfg).unwrap();

        let pairing_path = dir.path().join(PAIRING_FILE);
        let status = std::process::Command::new("mkfifo")
            .arg(&pairing_path)
            .status()
            .expect("mkfifo available on unix");
        assert!(status.success(), "mkfifo failed");

        let kc = SharedSlots::default();
        let plan_err = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .err()
            .expect("FIFO pairing.json must fail in planner");
        assert!(
            plan_err.contains("failed to read pairing.json"),
            "unexpected planner error: {plan_err}"
        );

        let rec_err = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .err()
            .expect("FIFO pairing.json must fail in recovery");
        assert!(
            rec_err.contains("failed to read pairing.json"),
            "unexpected recovery error: {rec_err}"
        );
    }

    /// R8 (PRRT_kwDORwZVOM7Fikdf): non-UTF-8 folder paths must not collide onto a lossy
    /// owner tag; they fail closed with no owner and leave shared keychain entries alone.
    #[cfg(unix)]
    #[test]
    fn r8_non_utf8_folder_paths_have_no_owner_and_do_not_collide() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let base = tempfile::TempDir::new().unwrap();
        let dir_a = base.path().join(OsStr::from_bytes(b"folder-\xff"));
        let dir_b = base.path().join(OsStr::from_bytes(b"folder-\xfe"));
        // APFS on macOS rejects non-UTF-8 directory creation (EILSEQ); on filesystems
        // that allow it (e.g. Linux ext4/tmpfs), create both and also check owner IDs.
        let created =
            std::fs::create_dir_all(&dir_a).is_ok() && std::fs::create_dir_all(&dir_b).is_ok();

        assert_eq!(folder_path(&dir_a), None);
        assert_eq!(folder_path(&dir_b), None);
        if created {
            assert_eq!(pairing_owner_id(&dir_a), "");
            assert_eq!(pairing_owner_id(&dir_b), "");
        }
    }

    /// R8 (PRRT_kwDORwZVOM7Fikd_): a fallback-only publication or Leave that stages no
    /// shared entry must preserve an existing `.pairing-staged.json` marker.
    #[test]
    fn r8_fallback_publish_preserves_existing_staged_marker() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://a.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        write_staged_marker(dir.path(), ACCOUNT_PAIRING_ALT, "rev-stale", &owner).unwrap();

        // FallbackOnly simulates an unavailable optional keychain so `staged` is None.
        let _rev2 = publish_pairing_locked_with(
            dir.path(),
            &FallbackOnly,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            "https://b.example.test:8443",
            "en-b",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();

        assert!(
            dir.path().join(STAGED_PAIRING_FILE).exists(),
            "fallback-only publication must not clear an existing staged marker"
        );
    }

    /// R8 (PRRT_kwDORwZVOM7FikeJ): `read_staged_marker` must use the bounded, nonblocking
    /// reader, rejecting oversized and non-regular markers as errors while preserving them.
    #[test]
    fn r8_staged_marker_bounded_nonblocking_rejects_oversized_and_fifo() {
        let dir = tempfile::TempDir::new().unwrap();
        let marker = dir.path().join(STAGED_PAIRING_FILE);
        std::fs::write(&marker, vec![b'x'; PAIRING_CREDENTIAL_LIMIT + 1]).unwrap();

        let err = read_staged_marker(dir.path())
            .err()
            .expect("oversized staged marker must return an error");
        assert!(err.contains(STAGED_PAIRING_FILE), "unexpected error: {err}");
        assert!(
            marker.exists(),
            "unreadable staged marker must be preserved on disk"
        );

        #[cfg(unix)]
        {
            std::fs::remove_file(&marker).unwrap();
            let status = std::process::Command::new("mkfifo")
                .arg(&marker)
                .status()
                .expect("mkfifo available on unix");
            assert!(status.success());
            let err = read_staged_marker(dir.path())
                .err()
                .expect("FIFO staged marker must fail immediately without blocking");
            assert!(err.contains(STAGED_PAIRING_FILE), "unexpected error: {err}");
            assert!(marker.exists());
        }
    }

    /// R8 (Outside-diff Major, config.rs:393-394): when the shared keychain holds another
    /// revision and this folder's fallback file is unreadable or malformed, a
    /// worker-preserving save must be rejected, while a missing fallback is valid and
    /// explicit Leave stays independent of the fallback read.
    #[test]
    fn r8_unreadable_or_malformed_fallback_rejected_on_worker_preserving_save() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(
            dir.path(),
            "rev-cur",
            "https://hub.example.test:8443",
            false,
        );
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &untagged_credential("rev-other"));

        // 1. Malformed fallback file -> worker-preserving key clear must fail.
        let fb_path = dir.path().join(FALLBACK_PAIRING);
        std::fs::write(&fb_path, "{not-valid-json").unwrap();
        let err = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .err()
            .expect("malformed fallback must reject worker-preserving save");
        assert!(
            err.contains("invalid pairing credential JSON"),
            "unexpected error: {err}"
        );

        // Explicit Leave stays independent of the malformed fallback.
        let leave_plan = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", true, "", false)
            .expect("Leave must stay independent of unreadable fallback");
        assert!(matches!(
            leave_plan,
            PairingPlan::Publish { left: true, .. }
        ));

        // 2. Oversized / unreadable fallback file -> worker-preserving key clear must fail.
        std::fs::write(&fb_path, vec![b'a'; PAIRING_CREDENTIAL_LIMIT + 1]).unwrap();
        let err = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .err()
            .expect("oversized fallback must reject worker-preserving save");
        assert!(err.contains(FALLBACK_PAIRING), "unexpected error: {err}");

        // 3. Readable matching fallback -> worker is preserved.
        let matching = serde_json::json!({
            "revision": "rev-cur",
            "worker": "wk-preserved",
            "enrolment": "en-old",
        })
        .to_string();
        std::fs::write(&fb_path, &matching).unwrap();
        let keep_plan = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .expect("matching fallback must succeed");
        assert!(matches!(
            keep_plan,
            PairingPlan::Publish { ref worker, left: false, .. } if worker == "wk-preserved"
        ));

        // 4. Genuinely missing fallback -> valid with empty worker.
        std::fs::remove_file(&fb_path).unwrap();
        let missing_plan = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .expect("genuinely missing fallback must be accepted");
        assert!(matches!(
            missing_plan,
            PairingPlan::Publish { ref worker, left: false, .. } if worker.is_empty()
        ));
    }

    /// R8 (Arch Minor 1): `get_settings_state`, `save_settings`, and `get_app_state`
    /// must not serialize persisted collector keys or unknown flattened `extra` fields
    /// to the renderer.
    #[tokio::test]
    async fn r8_settings_and_app_state_omit_collector_keys_and_unknown_extra_fields() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = DesktopConfig::default();
        cfg.collector_keys.earnfm_supabase_anon_key = Some("earnfm-secret-token-123".to_owned());
        cfg.collector_keys.repocket_firebase_key = Some("repocket-secret-token-456".to_owned());
        cfg.extra.insert(
            "unknownSecretField".to_owned(),
            serde_json::Value::String("extra-secret-789".to_owned()),
        );
        write_config_atomic(dir.path(), &cfg).unwrap();

        let app = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        app.startup(start_current(dir.path())).unwrap();

        let settings_json = serde_json::to_string(&app.get_settings_state().unwrap()).unwrap();
        let saved_json =
            serde_json::to_string(&app.save_settings(&BTreeMap::new()).await.unwrap()).unwrap();
        let app_json = serde_json::to_string(&app.get_app_state().await.unwrap()).unwrap();

        for (label, json) in [
            ("get_settings_state", settings_json),
            ("save_settings", saved_json),
            ("get_app_state", app_json),
        ] {
            assert!(
                !json.contains("earnfm-secret-token-123"),
                "{label} leaked earnfm collector key"
            );
            assert!(
                !json.contains("repocket-secret-token-456"),
                "{label} leaked repocket collector key"
            );
            assert!(
                !json.contains("unknownSecretField") && !json.contains("extra-secret-789"),
                "{label} leaked unknown flattened config field"
            );
            assert!(
                !json.contains("collectorKeys"),
                "{label} serialized raw collectorKeys object"
            );
        }
    }

    /// R8 (Arch Minor 2): a committed Leave's firewall retirement must persist on disk
    /// across restart until the firewall provider acknowledges removal (`Ok(())`), bound
    /// to the Leave's revision, and clear when a newer re-join supersedes it.
    #[tokio::test]
    async fn r8_leave_firewall_retirement_persists_across_restart_until_acknowledged() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir.path(),
            "rev-join",
            "https://hub.example.test:8443",
            false,
        );

        // First run: firewall needs a rule, but remove_rule fails (simulating crash or
        // elevation failure after pairing.json committed).
        let fw1 = Arc::new(crate::traits::FakeFirewall::new(true));
        fw1.set_failure(Some(crate::traits::FirewallError::ElevationCancelled(
            "elevation cancelled".to_owned(),
        )));
        let mut engines1 = test_engines().0;
        engines1.firewall = Arc::clone(&fw1) as Arc<dyn Firewall>;
        let app1 = DesktopApp::new(engines1, Arc::new(crate::events::NoopEventSink));
        app1.startup(start_current(dir.path())).unwrap();

        let mut leave = BTreeMap::new();
        leave.insert("upstreamUrl".to_owned(), String::new());
        let left_state = app1.save_settings(&leave).await.unwrap();
        let leave_rev = left_state.config.pairing_revision.clone();
        assert!(
            dir.path().join(FIREWALL_RETIRE_FILE).exists(),
            "failed firewall removal must keep retirement marker on disk"
        );
        app1.shutdown().unwrap();

        // Second run (restart): config.json and pairing.json already agree on `leave_rev`.
        // Startup must reload the persisted retirement marker and deliver it with a guard
        // bound to `leave_rev`; once acknowledged, the marker is cleared.
        let fw2 = Arc::new(crate::traits::FakeFirewall::new(true));
        let mut engines2 = test_engines().0;
        engines2.firewall = Arc::clone(&fw2) as Arc<dyn Firewall>;
        let app2 = DesktopApp::new(engines2, Arc::new(crate::events::NoopEventSink));
        app2.startup(start_current(dir.path())).unwrap();
        app2.deliver_startup_effects().await;

        let calls = fw2.calls();
        assert_eq!(
            calls,
            vec![format!(
                "remove_rule:{SERVER_COMMANDS_FIREWALL_RULE_ID}:rev={leave_rev}"
            )],
            "restart must retry persisted Leave retirement bound to leave_rev"
        );
        assert!(
            !dir.path().join(FIREWALL_RETIRE_FILE).exists(),
            "acknowledged removal must clear the retirement marker"
        );
        app2.shutdown().unwrap();
    }

    /// R8b (M1): the renderer-facing rows carry blank collector keys, so a full-form
    /// settings save (e.g. changing only displayCurrency) must preserve both stored keys;
    /// clearing requires an explicit clear flag, and the renderer still never sees values.
    #[tokio::test]
    async fn review_r8_settings_round_trip_keeps_collector_keys() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = DesktopConfig::default();
        cfg.collector_keys.earnfm_supabase_anon_key = Some("earnfm-probe-key".to_owned());
        cfg.collector_keys.repocket_firebase_key = Some("repocket-probe-key".to_owned());
        write_config_atomic(dir.path(), &cfg).unwrap();

        let app = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        app.startup(start_current(dir.path())).unwrap();
        let state = app.get_settings_state().unwrap();
        let mut values: BTreeMap<String, String> = state
            .environment
            .iter()
            .filter(|row| !row.read_only)
            .map(|row| (row.key.clone(), row.value.clone()))
            .collect();
        assert_eq!(
            values.get("earnfmSupabaseAnonKey").map(String::as_str),
            Some("")
        );
        assert_eq!(
            values.get("repocketFirebaseKey").map(String::as_str),
            Some("")
        );
        values.insert("displayCurrency".to_owned(), "EUR".to_owned());
        app.save_settings(&values).await.unwrap();

        let (after, _) = load_config(dir.path()).unwrap();
        assert_eq!(after.display_currency, "EUR");
        assert_eq!(
            after.collector_keys.earnfm_supabase_anon_key.as_deref(),
            Some("earnfm-probe-key"),
            "a round-tripped settings save erased the EarnFM collector key"
        );
        assert_eq!(
            after.collector_keys.repocket_firebase_key.as_deref(),
            Some("repocket-probe-key"),
            "a round-tripped settings save erased the Repocket collector key"
        );

        // Explicit update writes a new EarnFM key while leaving Repocket untouched.
        let mut update = BTreeMap::new();
        update.insert(
            "earnfmSupabaseAnonKey".to_owned(),
            "earnfm-updated-key".to_owned(),
        );
        update.insert("repocketFirebaseKey".to_owned(), String::new());
        let updated_state = app.save_settings(&update).await.unwrap();
        let updated_json = serde_json::to_string(&updated_state).unwrap();
        assert!(
            !updated_json.contains("earnfm-updated-key"),
            "save_settings leaked updated EarnFM key"
        );
        let (after_update, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            after_update
                .collector_keys
                .earnfm_supabase_anon_key
                .as_deref(),
            Some("earnfm-updated-key")
        );
        assert_eq!(
            after_update.collector_keys.repocket_firebase_key.as_deref(),
            Some("repocket-probe-key")
        );

        // Explicit clear flags remove only the named key.
        let mut clear_earnfm = BTreeMap::new();
        clear_earnfm.insert("clearEarnfmSupabaseAnonKey".to_owned(), "true".to_owned());
        clear_earnfm.insert("earnfmSupabaseAnonKey".to_owned(), String::new());
        clear_earnfm.insert("repocketFirebaseKey".to_owned(), String::new());
        app.save_settings(&clear_earnfm).await.unwrap();
        let (after_clear_one, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            after_clear_one.collector_keys.earnfm_supabase_anon_key,
            Some(String::new())
        );
        assert_eq!(
            after_clear_one
                .collector_keys
                .repocket_firebase_key
                .as_deref(),
            Some("repocket-probe-key")
        );

        let mut clear_repocket = BTreeMap::new();
        clear_repocket.insert("clearRepocketFirebaseKey".to_owned(), "true".to_owned());
        app.save_settings(&clear_repocket).await.unwrap();
        let (after_clear_both, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            after_clear_both.collector_keys.repocket_firebase_key,
            Some(String::new())
        );
    }

    /// R8b (m1): a transient failure to read this folder's owner ID must keep the
    /// R8b (m3): if the Leave firewall-retirement marker cannot be written, neither a
    /// live Leave nor interrupted-publication completion may commit `pairing.json`.
    #[test]
    fn r8b_leave_refuses_to_commit_when_firewall_marker_write_fails() {
        // The marker is absent, so its read succeeds; only the injected write failure
        // may stop pairing.json from advancing.
        // 1. Live Leave via publish_pairing_locked_with.
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir.path(),
            "rev-join",
            "https://hub.example.test:8443",
            false,
        );
        let fw_marker = dir.path().join(FIREWALL_RETIRE_FILE);
        assert_eq!(
            read_firewall_retire_marker(dir.path())
                .unwrap()
                .map(|m| m.revision),
            None
        );

        let kc = SharedSlots::default();
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        let fail = FailFirewallRetireWriteGuard::enable();
        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            true,
            &mut cfg,
            "rev-join",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect_err("Leave must fail when firewall retirement marker cannot be written");
        assert!(
            err.contains("injected test I/O error"),
            "the injected marker write failure must be what stops the Leave: {err}"
        );

        let pairing = read_pairing_file(dir.path()).unwrap().unwrap();
        assert_eq!(pairing.revision, "rev-join");
        assert_eq!(pairing.server_url, "https://hub.example.test:8443");
        let (cfg_after, _) = load_config(dir.path()).unwrap();
        assert_eq!(cfg_after.pairing_revision, "rev-join");
        assert_eq!(cfg_after.mode, "follower");
        assert!(!fw_marker.exists());

        // Once the marker can be written, the same Leave commits and persists it.
        drop(fail);
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        let rev = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            true,
            &mut cfg,
            "rev-join",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("Leave must commit once the marker write succeeds");
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            rev
        );
        assert_eq!(
            read_firewall_retire_marker(dir.path())
                .unwrap()
                .map(|m| m.revision),
            Some(rev)
        );

        // 2. Interrupted Leave completion via complete_interrupted_publication_locked.
        let dir2 = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir2.path(),
            "rev-join",
            "https://hub.example.test:8443",
            false,
        );
        let (mut cfg2, _) = load_config(dir2.path()).unwrap();
        cfg2.pairing_revision = "rev-leave".to_owned();
        cfg2.upstream_url.clear();
        cfg2.mode = "lead".to_owned();
        write_config_atomic(dir2.path(), &cfg2).unwrap();

        let fw_marker2 = dir2.path().join(FIREWALL_RETIRE_FILE);
        let fail = FailFirewallRetireWriteGuard::enable();
        let err2 = complete_interrupted_publication_locked(dir2.path(), &kc, &Ok(None), true)
            .err()
            .expect("interrupted Leave must fail when firewall marker cannot be written");
        assert!(
            err2.contains("injected test I/O error"),
            "the injected marker write failure must be what stops the completion: {err2}"
        );
        assert_eq!(
            read_pairing_file(dir2.path()).unwrap().unwrap().revision,
            "rev-join",
            "pairing.json must not advance without the firewall retirement marker"
        );
        assert!(!fw_marker2.exists());

        // Once the marker can be written, interrupted completion succeeds and persists it.
        drop(fail);
        let rec = complete_interrupted_publication_locked(dir2.path(), &kc, &Ok(None), true)
            .unwrap()
            .expect("interrupted Leave must recover once marker path is writable");
        assert!(rec.left);
        assert_eq!(rec.revision, "rev-leave");
        assert_eq!(
            read_pairing_file(dir2.path()).unwrap().unwrap().revision,
            "rev-leave"
        );
        assert!(fw_marker2.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn r9_with_config_lock_rejects_fifo_without_blocking() {
        let dir = tempfile::TempDir::new().unwrap();
        let lock_path = dir.path().join(CONFIG_LOCK_FILE);
        let status = std::process::Command::new("mkfifo")
            .arg(&lock_path)
            .status()
            .expect("mkfifo must succeed");
        assert!(status.success(), "mkfifo exited with {status}");

        let path_clone = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let res = with_config_lock(&path_clone, || Ok(()));
            let _ = tx.send(res);
        });
        let res = rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("with_config_lock blocked on a FIFO instead of rejecting it");
        assert!(
            res.is_err(),
            "with_config_lock must reject a FIFO lock file, got {res:?}"
        );

        // Regular file lock still works normally.
        std::fs::remove_file(&lock_path).unwrap();
        with_config_lock(dir.path(), || Ok(())).expect("regular config lock must succeed");
    }

    #[test]
    fn r9_write_config_atomic_uses_private_runtime_writer() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = DesktopConfig::default();
        cfg.collector_keys.earnfm_supabase_anon_key = Some("earnfm-secret".to_owned());
        write_config_atomic(dir.path(), &cfg).unwrap();
        let (loaded, existed) = load_config(dir.path()).unwrap();
        assert!(existed);
        assert_eq!(
            loaded.collector_keys.earnfm_supabase_anon_key.as_deref(),
            Some("earnfm-secret")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(CONFIG_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "config.json must be mode 0600");

            // `write_private_atomic` opens the parent directory before renaming so it can
            // fsync the directory entry; a 0300 (non-readable) parent fails cleanly with
            // nothing published when the OS enforces mode bits (skip only the denial
            // subcase when running as root with DAC override).
            let sub = dir.path().join("unreadable-parent");
            std::fs::create_dir(&sub).unwrap();
            std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o300)).unwrap();
            let denies_dir_open = std::fs::File::open(&sub).is_err();
            if denies_dir_open {
                let res = write_config_atomic(&sub, &cfg);
                std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
                assert!(
                    res.is_err(),
                    "write_config_atomic must delegate to desktop_runtime's private atomic writer"
                );
                assert!(
                    !sub.join(CONFIG_FILE).exists(),
                    "failed private atomic write must not publish config.json"
                );
            } else {
                std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn r9_pending_firewall_retirement_survives_key_only_save_and_clears_on_rejoin() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(
            dir.path(),
            "rev-initial",
            "https://hub.example.test:8443",
            false,
        );
        cfg.first_run_complete = true;
        write_config_atomic(dir.path(), &cfg).unwrap();

        let fw1 = Arc::new(crate::traits::FakeFirewall::new(true));
        fw1.set_failure(Some(crate::traits::FirewallError::ElevationCancelled(
            "elevation cancelled".to_owned(),
        )));
        let mut engines1 = test_engines().0;
        engines1.firewall = Arc::clone(&fw1) as Arc<dyn Firewall>;
        let app = DesktopApp::new(engines1, Arc::new(crate::events::NoopEventSink));
        app.startup(start_current(dir.path())).unwrap();

        // 1. Leave while firewall provider fails -> marker persists for rev A.
        let mut leave_vals = BTreeMap::new();
        leave_vals.insert("upstreamUrl".to_owned(), String::new());
        app.save_settings(&leave_vals).await.unwrap();
        let rev_a = read_pairing_file(dir.path()).unwrap().unwrap().revision;
        let marker_a = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("Leave must persist firewall retirement marker");
        assert_eq!(marker_a.revision, rev_a);

        // 2. Key-only save while firewall provider still fails -> advances to rev B,
        //    stays unpaired, and MUST carry the pending firewall marker forward to rev B.
        let mut key_only = BTreeMap::new();
        key_only.insert("upstreamKey".to_owned(), "enrol-key-only".to_owned());
        app.save_settings(&key_only).await.unwrap();
        let p_b = read_pairing_file(dir.path()).unwrap().unwrap();
        assert!(p_b.server_url.is_empty(), "key-only save stays unpaired");
        assert_ne!(p_b.revision, rev_a, "key-only save advances revision");
        let marker_b = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("pending firewall retirement marker must survive key-only save");
        assert_eq!(
            marker_b.revision, p_b.revision,
            "marker must track the current unpaired revision"
        );
        app.shutdown().unwrap();

        // 3. Next startup recovers the pending removal guarded against rev B and clears it
        //    once the firewall provider succeeds.
        let fw2 = Arc::new(crate::traits::FakeFirewall::new(true));
        let mut engines2 = test_engines().0;
        engines2.firewall = Arc::clone(&fw2) as Arc<dyn Firewall>;
        let app2 = DesktopApp::new(engines2, Arc::new(crate::events::NoopEventSink));
        app2.startup(start_current(dir.path())).unwrap();
        app2.deliver_startup_effects().await;
        assert!(
            read_firewall_retire_marker(dir.path()).unwrap().is_none(),
            "firewall retirement marker must be cleared after provider acknowledges removal"
        );
        assert_eq!(
            fw2.calls(),
            vec![format!(
                "remove_rule:{SERVER_COMMANDS_FIREWALL_RULE_ID}:rev={}",
                p_b.revision
            )],
            "firewall rule must be removed on recovery after key-only save, guarded against rev B"
        );
        app2.shutdown().unwrap();

        // 4. Confirmed rejoin (with a live worker) supersedes a pending marker without
        //    removing the rule.
        let dir2 = tempfile::TempDir::new().unwrap();
        let mut cfg2 = seed_pairing(
            dir2.path(),
            "rev-rejoined",
            "https://hub.example.test:8443",
            false,
        );
        cfg2.first_run_complete = true;
        write_config_atomic(dir2.path(), &cfg2).unwrap();
        write_firewall_retire_marker(
            dir2.path(),
            "rev-older-leave",
            SERVER_COMMANDS_FIREWALL_RULE_ID,
        )
        .unwrap();
        let owner2 = pairing_owner_id(dir2.path());
        let joined_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-rejoined",
            worker: "wk-rejoined",
            enrolment: "",
            owner: &owner2,
        })
        .unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &joined_cred);
        let rec =
            complete_interrupted_publication_locked(dir2.path(), &kc, &Ok(None), true).unwrap();
        assert!(
            rec.is_none(),
            "rejoin must not schedule stale firewall removal"
        );
        assert!(
            read_firewall_retire_marker(dir2.path()).unwrap().is_none(),
            "rejoin must clear stale firewall retirement marker"
        );
    }

    #[tokio::test]
    async fn r9_cleared_collector_keys_stay_cleared_across_restart_with_env_set() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut env = BTreeMap::new();
        env.insert(
            "CASHPILOT_EARNFM_SUPABASE_ANON_KEY".to_owned(),
            "env-earnfm-key".to_owned(),
        );
        env.insert(
            "CASHPILOT_REPOCKET_FIREBASE_KEY".to_owned(),
            "env-repocket-key".to_owned(),
        );

        // 1. First start imports both keys from environment.
        let app1 = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        let mut opts1 = StartupOptions::new(dir.path());
        opts1.env = env.clone();
        app1.startup(opts1).unwrap();
        let (cfg1, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            cfg1.collector_keys.earnfm_supabase_anon_key.as_deref(),
            Some("env-earnfm-key")
        );
        assert_eq!(
            cfg1.collector_keys.repocket_firebase_key.as_deref(),
            Some("env-repocket-key")
        );

        // 2. Explicitly clear both keys.
        let mut clear_vals = BTreeMap::new();
        clear_vals.insert("clearEarnfmSupabaseAnonKey".to_owned(), "true".to_owned());
        clear_vals.insert("clearRepocketFirebaseKey".to_owned(), "true".to_owned());
        app1.save_settings(&clear_vals).await.unwrap();
        app1.shutdown().unwrap();

        // 3. Restart with the same env vars still set -> neither key may be re-imported!
        let app2 = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        let mut opts2 = StartupOptions::new(dir.path());
        opts2.env = env.clone();
        app2.startup(opts2).unwrap();
        let (cfg2, _) = load_config(dir.path()).unwrap();
        assert!(
            cfg2.collector_keys
                .earnfm_supabase_anon_key
                .as_deref()
                .is_none_or(|s| s.is_empty()),
            "cleared EarnFM key must not be re-imported from env on restart, got {:?}",
            cfg2.collector_keys.earnfm_supabase_anon_key
        );
        assert!(
            cfg2.collector_keys
                .repocket_firebase_key
                .as_deref()
                .is_none_or(|s| s.is_empty()),
            "cleared Repocket key must not be re-imported from env on restart, got {:?}",
            cfg2.collector_keys.repocket_firebase_key
        );

        // 4. A later non-blank replacement overrides the cleared state.
        let mut replace_vals = BTreeMap::new();
        replace_vals.insert(
            "earnfmSupabaseAnonKey".to_owned(),
            "new-earnfm-key".to_owned(),
        );
        app2.save_settings(&replace_vals).await.unwrap();
        let (cfg3, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            cfg3.collector_keys.earnfm_supabase_anon_key.as_deref(),
            Some("new-earnfm-key")
        );
        app2.shutdown().unwrap();
    }

    #[test]
    fn r9_leave_refuses_to_advance_when_owner_unreadable_and_keychain_unavailable() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-go", "https://a.example.test:8443", false);
        // Keychain returns Unavailable so legacy adoption cannot tag the Go-era entry.
        let kc = FallbackOnly;
        // Simulate client ID unreadable (owner == "") so no valid legacy retirement
        // marker can be written while config.json and pairing.json remain writable.
        let client_id_path =
            cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path());
        let _ = std::fs::remove_file(&client_id_path);
        std::fs::create_dir_all(&client_id_path).unwrap();
        std::fs::write(client_id_path.join("block"), "x").unwrap();

        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-go",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect_err("Leave must refuse to advance when owner ID cannot be read");
        assert!(
            err.contains("owned pairing slot retirement") && err.contains("data/.client_id"),
            "error must name data/.client_id and next step: {err}"
        );
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-go",
            "pairing.json must not advance without a durable owned retirement record"
        );
        let (cfg_after, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            cfg_after.pairing_revision, "rev-go",
            "config.json must not advance without a durable owned retirement record"
        );
    }

    #[test]
    fn r9_staged_marker_preserves_on_empty_owner_and_startup_lock_failure() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        assert!(!owner.is_empty());
        write_staged_marker(dir.path(), ACCOUNT_PAIRING, "rev-staged", &owner).unwrap();
        let kc = SharedSlots::default();

        // 1. Transient empty owner in recover_staged_slot_with_lock preserves the marker.
        let lock = AccountKeychainGuard { file: None };
        let record = read_staged_marker(dir.path()).unwrap().unwrap();
        recover_staged_slot_with_lock(&lock, dir.path(), &kc, &record, "", &[]);
        assert!(
            dir.path().join(STAGED_PAIRING_FILE).exists(),
            "empty owner must preserve staged marker"
        );

        // 2. Startup recover_staged_slot_locked returns Ok(()) and preserves marker on
        //    account-lock failure.
        let bad_lock: KeychainLockPath = Err("simulated account lock failure".to_owned());
        recover_staged_slot_locked(dir.path(), &kc, &bad_lock, &[])
            .expect("startup staged recovery must defer on account lock failure");
        assert!(
            dir.path().join(STAGED_PAIRING_FILE).exists(),
            "staged marker must be preserved when account lock fails"
        );
    }

    #[test]
    fn r9b_startup_unpaired_firewall_carry_and_best_effort_on_write_error() {
        let dir = tempfile::TempDir::new().unwrap();
        // Unpaired folder: config.json and pairing.json both at rev-b (server_url empty),
        // while the persisted firewall marker names an older unpaired revision rev-a.
        let mut cfg = seed_pairing(dir.path(), "rev-b", "", false);
        cfg.first_run_complete = true;
        write_config_atomic(dir.path(), &cfg).unwrap();
        write_firewall_retire_marker(dir.path(), "rev-a", SERVER_COMMANDS_FIREWALL_RULE_ID)
            .unwrap();
        let kc = SharedSlots::default();

        // 1. F1: if carrying the marker forward fails to write on startup/save, log and
        //    return Ok(None) while preserving the old marker (never fail startup or save).
        {
            let _fail = FailFirewallRetireWriteGuard::enable();
            let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), true)
                .expect("unpaired startup firewall carry write error must not fail startup");
            assert!(
                rec.is_none(),
                "failed carry write must defer recovery instead of returning a half-carried rev"
            );
            let still = read_firewall_retire_marker(dir.path())
                .unwrap()
                .expect("failed carry write must preserve the existing marker");
            assert_eq!(still.revision, "rev-a");
        }

        // 2. F3c (M10): once writable, startup carries the marker forward to rev-b and
        //    returns a firewall_only recovery bound to rev-b.
        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), true)
            .unwrap()
            .expect("unpaired startup must carry older firewall marker forward to rev-b");
        assert!(rec.firewall_only);
        assert!(rec.retire_firewall);
        assert_eq!(rec.revision, "rev-b");
        let carried = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("carried firewall marker must be on disk");
        assert_eq!(carried.revision, "rev-b");
    }

    #[test]
    fn r10_unreadable_owner_error_advises_restore_not_delete() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-go", "https://a.example.test:8443", false);
        let kc = FallbackOnly;
        let client_id_path =
            cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path());
        let _ = std::fs::remove_file(&client_id_path);
        std::fs::create_dir_all(&client_id_path).unwrap();
        std::fs::write(client_id_path.join("block"), "x").unwrap();

        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-go",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect_err("Leave must refuse when owner is unreadable");
        assert!(
            err.contains("restore") && err.contains("data/.client_id"),
            "remediation must advise restoring original data/.client_id: {err}"
        );
        assert!(
            !err.contains("remove data/.client_id"),
            "remediation must not advise deleting data/.client_id in place: {err}"
        );
    }

    #[test]
    fn r10_firewall_marker_read_error_leaves_shared_slot_unstaged() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = DesktopConfig::default();
        write_config_atomic(dir.path(), &cfg).unwrap();
        let kc = SharedSlots::default();
        // Block `.pairing-firewall-retire.json` with a directory so reading it fails.
        let fw_dir = dir.path().join(FIREWALL_RETIRE_FILE);
        std::fs::create_dir(&fw_dir).unwrap();
        std::fs::write(fw_dir.join("block"), "x").unwrap();

        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            true,
            &mut cfg,
            "",
            "https://hub.example.test:8443",
            "",
            "wk-1",
            false,
            write_file_atomic,
        )
        .expect_err("unreadable firewall marker must fail publication");
        assert!(
            err.contains(FIREWALL_RETIRE_FILE),
            "unexpected error: {err}"
        );
        assert!(
            matches!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT),
                Err(KeychainError::NotFound)
            ),
            "firewall marker read failure must not leave a staged credential in the shared slot"
        );
        assert!(
            !dir.path().join(STAGED_PAIRING_FILE).exists(),
            "firewall marker read failure must not leave a staged marker on disk"
        );
    }

    #[test]
    fn r10_interrupted_leave_reuses_firewall_marker_matching_target_revision() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir.path(),
            "rev-join",
            "https://hub.example.test:8443",
            false,
        );
        // Live Leave already persisted firewall marker for rev-leave and wrote rev-leave to config.json.
        write_firewall_retire_marker(dir.path(), "rev-leave", SERVER_COMMANDS_FIREWALL_RULE_ID)
            .unwrap();
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        cfg.pairing_revision = "rev-leave".to_owned();
        cfg.upstream_url.clear();
        cfg.mode = "lead".to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();

        let kc = SharedSlots::default();
        // Replacement writes fail, but the existing valid marker for rev-leave must be reused!
        let _fail = FailFirewallRetireWriteGuard::enable();
        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), true)
            .expect("interrupted Leave must reuse existing valid firewall marker for rev-leave")
            .expect("interrupted Leave must complete");
        assert_eq!(rec.revision, "rev-leave");
        assert!(rec.left);
        assert!(rec.retire_firewall);
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-leave"
        );
        let fw = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("firewall marker must remain on disk");
        assert_eq!(fw.revision, "rev-leave");
    }

    #[test]
    fn r10_leave_persists_owned_slot_retirement_until_keychain_cleanup_succeeds() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        struct FailDeleteSlots {
            inner: SharedSlots,
            fail_delete: std::sync::atomic::AtomicBool,
        }
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for FailDeleteSlots {
            fn get(&self, s: &str, a: &str) -> Result<Secret, KeychainError> {
                self.inner.get(s, a)
            }
            fn set(&self, s: &str, a: &str, v: &Secret) -> Result<(), KeychainError> {
                self.inner.set(s, a, v)
            }
            fn delete(&self, s: &str, a: &str) -> Result<(), KeychainError> {
                if self.fail_delete.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("delete failed".to_owned()));
                }
                self.inner.delete(s, a)
            }
            fn is_always_present(&self) -> bool {
                true
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        let owned = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-1",
            enrolment: "enrol-1",
            owner: &owner,
        })
        .unwrap();
        let kc = FailDeleteSlots {
            inner: SharedSlots::with(ACCOUNT_PAIRING, &owned),
            fail_delete: std::sync::atomic::AtomicBool::new(true),
        };

        // 1. Leave commits while keychain delete fails -> rev-1 remains in keychain for now.
        let rev2 = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("Leave must commit even when post-commit delete fails");
        assert_ne!(rev2, "rev-1");
        assert!(
            kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING).is_ok(),
            "simulated delete failure kept rev-1 in keychain"
        );

        // 2. Keychain delete recovers -> next startup recovery MUST retire the owned rev-1 slot.
        kc.fail_delete
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(
            matches!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING),
                Err(KeychainError::NotFound)
            ),
            "startup recovery must retire the owned rev-1 slot left behind by Leave"
        );
    }

    #[test]
    fn r10_verify_enrolled_pairing_compares_canonical_urls() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(
            dir.path(),
            "rev-enrol",
            "https://hub.example.test:443",
            false,
        );
        cfg.first_run_complete = true;
        write_config_atomic(dir.path(), &cfg).unwrap();
        let owner = pairing_owner_id(dir.path());
        let owned = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-enrol",
            worker: "wk-1",
            enrolment: "enrol-key",
            owner: &owner,
        })
        .unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &owned);

        // Request URL has uppercase host and implicit default port; stored URL has lowercase + :443.
        let req = JoinRequest::new("https://HUB.EXAMPLE.TEST/", "enrol-key");
        verify_enrolled_pairing_locked(dir.path(), &kc, &req, None, "rev-enrol")
            .expect("verify_enrolled_pairing_locked must compare canonical URLs");

        // Negative cases (F4 / M4b): a different server or different port must be refused.
        let other_host = JoinRequest::new("https://other.example.test/", "enrol-key");
        verify_enrolled_pairing_locked(dir.path(), &kc, &other_host, None, "rev-enrol")
            .expect_err("different server host after enrolment must be refused");
        let other_port = JoinRequest::new("https://hub.example.test:8443/", "enrol-key");
        verify_enrolled_pairing_locked(dir.path(), &kc, &other_port, None, "rev-enrol")
            .expect_err("different server port after enrolment must be refused");
    }

    #[test]
    fn r10_pairing_publication_acquires_pairing_lock_before_config_lock() {
        // Part 1 (guards M2): holding pairing.json.lock prevents Leave from advancing config.json.
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        cfg.first_run_complete = true;
        write_config_atomic(dir.path(), &cfg).unwrap();

        let app = Arc::new(DesktopApp::new(
            test_engines().0,
            Arc::new(crate::events::NoopEventSink),
        ));
        app.startup(start_current(dir.path())).unwrap();

        let plock_path = dir.path().join("pairing.json.lock");
        let plock =
            cashpilot_desktop_runtime::crypto::open_regular_lock_file(&plock_path, true).unwrap();
        plock.lock().unwrap();

        let app_clone = Arc::clone(&app);
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_clone = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let res = rt.block_on(async move {
                let mut vals = BTreeMap::new();
                vals.insert("upstreamUrl".to_owned(), String::new());
                app_clone.save_settings(&vals).await
            });
            done_clone.store(true, std::sync::atomic::Ordering::SeqCst);
            res
        });

        // Wait well past a normal uncontended Leave (~100-300ms) and verify disk state
        // did NOT move while pairing.json.lock is held.
        std::thread::sleep(std::time::Duration::from_millis(1200));
        assert!(
            !done.load(std::sync::atomic::Ordering::SeqCst),
            "Leave must remain blocked while pairing.json.lock is held"
        );
        let (disk_while_locked, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            disk_while_locked.pairing_revision, "rev-1",
            "config.json must not advance while pairing.json.lock is held"
        );
        let _ = plock.unlock();
        drop(plock);
        handle
            .join()
            .unwrap()
            .expect("Leave must complete once pairing.json.lock is released");
        let (disk_after, _) = load_config(dir.path()).unwrap();
        assert_ne!(disk_after.pairing_revision, "rev-1");
        app.shutdown().unwrap();

        // Part 2 (guards M2b): verify lock order is pairing.json.lock BEFORE config.json.lock.
        // Hold config.json.lock externally, start Leave, and verify pairing.json.lock becomes
        // contended (try_lock fails with WouldBlock) while the writer waits on config.json.lock.
        let dir2 = tempfile::TempDir::new().unwrap();
        let mut cfg2 = seed_pairing(dir2.path(), "rev-1", "https://hub.example.test:8443", false);
        cfg2.first_run_complete = true;
        write_config_atomic(dir2.path(), &cfg2).unwrap();

        let app2 = Arc::new(DesktopApp::new(
            test_engines().0,
            Arc::new(crate::events::NoopEventSink),
        ));
        app2.startup(start_current(dir2.path())).unwrap();

        let clock_path = dir2.path().join(CONFIG_LOCK_FILE);
        let clock =
            cashpilot_desktop_runtime::crypto::open_regular_lock_file(&clock_path, true).unwrap();
        clock.lock().unwrap();

        let app2_clone = Arc::clone(&app2);
        let handle2 = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            rt.block_on(async move {
                let mut vals = BTreeMap::new();
                vals.insert("upstreamUrl".to_owned(), String::new());
                app2_clone.save_settings(&vals).await
            })
        });

        let plock2_path = dir2.path().join("pairing.json.lock");
        let plock2 =
            cashpilot_desktop_runtime::crypto::open_regular_lock_file(&plock2_path, true).unwrap();
        let mut pairing_held_while_waiting_on_config = false;
        for _ in 0..100 {
            match plock2.try_lock() {
                Err(std::fs::TryLockError::WouldBlock) => {
                    pairing_held_while_waiting_on_config = true;
                    break;
                }
                Ok(()) => {
                    let _ = plock2.unlock();
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::Error(e)) => panic!("unexpected try_lock error: {e}"),
            }
        }
        let _ = clock.unlock();
        drop(clock);
        drop(plock2);
        handle2
            .join()
            .unwrap()
            .expect("Leave must complete once config.json.lock is released");
        assert!(
            pairing_held_while_waiting_on_config,
            "writer must acquire pairing.json.lock BEFORE waiting on config.json.lock"
        );
        app2.shutdown().unwrap();
    }

    #[test]
    fn r10_post_publish_dir_sync_failure_preserves_staged_slot_and_reconciles_live_config() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = DesktopConfig::default();
        write_config_atomic(dir.path(), &cfg).unwrap();
        let kc = SharedSlots::default();

        // 1. Pairing publication where config.json is renamed into place before dir sync fails.
        //    The staged credential and staged marker MUST NOT be rolled back; next startup
        //    completion must finish pairing.json with the staged credential intact.
        {
            let _fail = FailConfigSyncAfterPublishGuard::enable();
            let err = publish_pairing_locked_with(
                dir.path(),
                &kc,
                &Ok(None),
                false,
                &mut cfg,
                "",
                "https://hub.example.test:8443",
                "",
                "wk-published",
                false,
                write_file_atomic,
            )
            .expect_err("post-publish dir sync error must still be reported");
            assert!(
                err.contains("already published"),
                "error must report that config.json was already published: {err}"
            );
        }
        let (cfg_on_disk, _) = load_config(dir.path()).unwrap();
        assert!(
            !cfg_on_disk.pairing_revision.is_empty(),
            "config.json on disk must carry the published revision"
        );
        assert!(
            kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT).is_ok(),
            "staged credential for already-published revision must NOT be rolled back"
        );
        assert!(
            dir.path().join(STAGED_PAIRING_FILE).exists(),
            "staged marker must remain intact for interrupted completion"
        );

        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .unwrap()
            .expect("startup recovery must complete the published revision");
        assert_eq!(rec.revision, cfg_on_disk.pairing_revision);
        let (p, cred) = read_pairing(dir.path(), &kc).unwrap().unwrap();
        assert_eq!(p.revision, cfg_on_disk.pairing_revision);
        assert_eq!(
            cred.expect("published credential must survive recovery")
                .worker,
            "wk-published"
        );

        // 2. Language write with post-publish dir sync failure reconciles live state to disk.
        let dir2 = tempfile::TempDir::new().unwrap();
        let app = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir2.path())).unwrap();
        {
            let _fail = FailConfigSyncAfterPublishGuard::enable();
            let err = app
                .set_language("es", &[])
                .expect_err("post-publish dir sync error must be returned to caller");
            assert!(err.contains("injected parent directory sync error"));
        }
        assert_eq!(
            live_config(&app).language,
            "es",
            "live config must reconcile to the already-published language on disk"
        );
        assert_eq!(app.active_locale().as_deref(), Some("es"));
        app.shutdown().unwrap();
    }

    #[test]
    fn r10_exported_publish_and_clear_pairing_credential_enforce_owner_check() {
        let dir_a = tempfile::TempDir::new().unwrap();
        let dir_b = tempfile::TempDir::new().unwrap();
        let kc = FakeKeychain::new(true);
        assert!(!pairing_slot_owner_id(dir_a.path()).is_empty());
        assert_ne!(
            pairing_slot_owner_id(dir_a.path()),
            pairing_slot_owner_id(dir_b.path())
        );

        // Folder A publishes its owned credential to slot 0.
        publish_pairing_credential(dir_a.path(), &kc, false, "rev-a", "wk-a", "enrol-a").unwrap();

        // Folder B must be refused from overwriting Folder A's shared slot.
        let err = publish_pairing_credential(dir_b.path(), &kc, false, "rev-b", "wk-b", "enrol-b")
            .expect_err("foreign folder must be refused from overwriting owned keychain slot");
        assert!(err.contains("not proven to belong"), "{err}");

        // Folder B clearing slot 0 must NOT delete Folder A's keychain entry and must report NotOurs.
        assert_eq!(
            clear_pairing_credential(dir_b.path(), &kc, false).unwrap(),
            PairingSlotClearStatus::NotOurs,
            "foreign folder clear must report NotOurs"
        );
        let backend = KeychainBackendAdapter(&kc);
        assert!(
            cashpilot_desktop_runtime::keychain::KeychainBackend::get(
                &backend,
                KEYRING_SERVICE,
                ACCOUNT_PAIRING,
            )
            .is_ok(),
            "foreign folder clear must not delete Folder A's credential"
        );

        // Folder A clearing slot 0 deletes its own entry cleanly and reports Cleared,
        // and a second clear reports Absent.
        assert_eq!(
            clear_pairing_credential(dir_a.path(), &kc, false).unwrap(),
            PairingSlotClearStatus::Cleared
        );
        assert_eq!(
            clear_pairing_credential(dir_a.path(), &kc, false).unwrap(),
            PairingSlotClearStatus::Absent
        );
        assert!(
            matches!(
                cashpilot_desktop_runtime::keychain::KeychainBackend::get(
                    &backend,
                    KEYRING_SERVICE,
                    ACCOUNT_PAIRING,
                ),
                Err(KeychainError::NotFound)
            ),
            "owning folder clear must delete its own credential"
        );

        // Unavailable keychain must return Err (never silent Ok on skipped/failed delete).
        struct UnavailKeychain;
        impl Keychain for UnavailKeychain {
            fn get(&self, _: &str, _: &str) -> Result<Secret, crate::traits::KeychainError> {
                Err(crate::traits::KeychainError::Unavailable(
                    "locked".to_owned(),
                ))
            }
            fn set(
                &self,
                _: &str,
                _: &str,
                _: &Secret,
            ) -> Result<(), crate::traits::KeychainError> {
                Err(crate::traits::KeychainError::Unavailable(
                    "locked".to_owned(),
                ))
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), crate::traits::KeychainError> {
                Err(crate::traits::KeychainError::Unavailable(
                    "locked".to_owned(),
                ))
            }
            fn is_always_present(&self) -> bool {
                false
            }
            fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
                Ok(None)
            }
        }
        clear_pairing_credential(dir_a.path(), &UnavailKeychain, false)
            .expect_err("unavailable keychain clear must return Err");
    }

    #[test]
    fn r10b_owned_retirement_keeps_marker_when_optional_keychain_unavailable() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        struct OptionalFlakySlots {
            inner: SharedSlots,
            unavailable: std::sync::atomic::AtomicBool,
        }
        impl KeychainBackend for OptionalFlakySlots {
            fn get(&self, s: &str, a: &str) -> Result<Secret, KeychainError> {
                if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable(
                        "secret service locked".to_owned(),
                    ));
                }
                self.inner.get(s, a)
            }
            fn set(&self, s: &str, a: &str, v: &Secret) -> Result<(), KeychainError> {
                if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable(
                        "secret service locked".to_owned(),
                    ));
                }
                self.inner.set(s, a, v)
            }
            fn delete(&self, s: &str, a: &str) -> Result<(), KeychainError> {
                if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable(
                        "secret service locked".to_owned(),
                    ));
                }
                self.inner.delete(s, a)
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        let owned = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-1",
            enrolment: "enrol-1",
            owner: &owner,
        })
        .unwrap();
        let kc = OptionalFlakySlots {
            inner: SharedSlots::with(ACCOUNT_PAIRING, &owned),
            unavailable: std::sync::atomic::AtomicBool::new(true),
        };

        // Leave while optional Secret Service is temporarily unavailable.
        let rev2 = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("Leave must commit when optional keychain is unavailable");
        assert_ne!(rev2, "rev-1");
        assert!(
            dir.path().join(OWNED_RETIRE_FILE).exists(),
            "owned-slot retirement marker must be kept when optional keychain is unavailable"
        );

        // Once Secret Service recovers, startup recovery must retire rev-1 and clear the marker.
        kc.unavailable
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(
            matches!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING),
                Err(KeychainError::NotFound)
            ),
            "owned rev-1 credential must be retired once optional keychain recovers"
        );
        assert!(
            !dir.path().join(OWNED_RETIRE_FILE).exists(),
            "owned-slot retirement marker must be cleared after cleanup succeeds"
        );
    }

    #[test]
    fn r11_clear_pairing_credential_removes_private_fallback_even_when_shared_fails() {
        struct UnavailKeychain;
        impl Keychain for UnavailKeychain {
            fn get(&self, _: &str, _: &str) -> Result<Secret, crate::traits::KeychainError> {
                Err(crate::traits::KeychainError::Unavailable(
                    "secret service unavailable".to_owned(),
                ))
            }
            fn set(
                &self,
                _: &str,
                _: &str,
                _: &Secret,
            ) -> Result<(), crate::traits::KeychainError> {
                Err(crate::traits::KeychainError::Unavailable(
                    "secret service unavailable".to_owned(),
                ))
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), crate::traits::KeychainError> {
                Err(crate::traits::KeychainError::Unavailable(
                    "secret service unavailable".to_owned(),
                ))
            }
            fn is_always_present(&self) -> bool {
                false
            }
            fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
                Ok(None)
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        // Publish while Secret Service is unavailable -> credential lands in private fallback file.
        publish_pairing_credential(dir.path(), &UnavailKeychain, false, "rev-fb", "wk-1", "k-1")
            .unwrap();
        let fb_path = dir.path().join(FALLBACK_PAIRING);
        assert!(fb_path.exists(), "fallback file must exist after publish");

        // Clearing under the same unavailable backend must STILL remove the private fallback,
        // while returning Err because shared keychain retirement could not be confirmed.
        clear_pairing_credential(dir.path(), &UnavailKeychain, false).expect_err(
            "shared retirement is still unconfirmed when Secret Service is unavailable",
        );
        assert!(
            !fb_path.exists(),
            "private fallback file must be removed even when shared retirement fails"
        );
    }

    #[test]
    fn r11_leave_refuses_to_advance_tagged_slot_when_owner_unreadable() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        assert!(!owner.is_empty());
        let tagged = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-1",
            enrolment: "enrol-1",
            owner: &owner,
        })
        .unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &tagged);

        // Corrupt data/.client_id so owner is unreadable while the tagged entry is still present.
        let cid = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path());
        std::fs::write(&cid, "not json").unwrap();
        assert!(pairing_owner_id(dir.path()).is_empty());

        // 1. Live Leave must refuse to advance without a retirement record.
        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect_err("Leave must refuse to advance tagged slot while owner ID is unreadable");
        assert!(
            err.contains("data/.client_id"),
            "error must include data/.client_id remediation: {err}"
        );
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-1",
            "pairing.json must not advance when owner ID is unreadable"
        );

        // 2. Interrupted Leave completion must also refuse when no retirement record exists.
        let mut cfg2 = cfg.clone();
        cfg2.pairing_revision = "rev-2".to_owned();
        cfg2.upstream_url.clear();
        cfg2.mode = "lead".to_owned();
        write_config_atomic(dir.path(), &cfg2).unwrap();
        let Err(err2) = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
        else {
            panic!(
                "interrupted Leave must refuse to advance tagged slot while owner ID is unreadable"
            );
        };
        assert!(err2.contains("data/.client_id"), "{err2}");
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-1"
        );
    }

    #[test]
    fn r11_second_leave_retains_prior_pending_owned_slot_retirement() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        struct OptionalToggleSlots {
            inner: SharedSlots,
            unavailable: std::sync::atomic::AtomicBool,
        }
        impl KeychainBackend for OptionalToggleSlots {
            fn get(&self, s: &str, a: &str) -> Result<Secret, KeychainError> {
                if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("locked".to_owned()));
                }
                self.inner.get(s, a)
            }
            fn set(&self, s: &str, a: &str, v: &Secret) -> Result<(), KeychainError> {
                if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("locked".to_owned()));
                }
                self.inner.set(s, a, v)
            }
            fn delete(&self, s: &str, a: &str) -> Result<(), KeychainError> {
                if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("locked".to_owned()));
                }
                self.inner.delete(s, a)
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-a", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        let owned_a = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-a",
            worker: "wk-a",
            enrolment: "enrol-a",
            owner: &owner,
        })
        .unwrap();
        let kc = OptionalToggleSlots {
            inner: SharedSlots::with(ACCOUNT_PAIRING, &owned_a),
            unavailable: std::sync::atomic::AtomicBool::new(true),
        };

        // 1. First Leave during outage records rev-a retirement.
        let rev_b = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-a",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .unwrap();

        // 2. Address-only rejoin during outage writes rev-c to fallback (same slot 0).
        let rev_c = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            &rev_b,
            "https://hub.example.test:8443",
            "",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();

        // 3. Second Leave during outage MUST NOT overwrite rev-a's pending retirement!
        let _rev_d = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            &rev_c,
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .unwrap();

        // 4. Keychain recovers -> startup recovery MUST retire rev-a from shared keychain!
        kc.unavailable
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(
            matches!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING),
                Err(KeychainError::NotFound)
            ),
            "prior pending owned-slot retirement (rev-a) must not be overwritten by a second Leave"
        );
        assert!(
            !dir.path().join(OWNED_RETIRE_FILE).exists(),
            "owned retirement marker must be cleared once all pending obligations succeed"
        );
    }

    #[test]
    fn r11_non_durable_config_rollback_retains_staged_credential() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-a", "https://hub.example.test:8443", false);
        let kc = SharedSlots::default();

        // write_pairing fails, and the config rollback rename succeeds but dir sync fails!
        let _err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-a",
            "https://hub.example.test:8443",
            "",
            "wk-b",
            false,
            |_path, _bytes| {
                FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(true));
                Err("injected pairing.json write failure".to_owned())
            },
        )
        .expect_err("failed pairing.json write must return error");
        FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(false));

        // Because the config rollback was NOT durable (dir sync failed), the staged credential
        // and staged marker MUST be retained rather than deleted.
        assert!(
            kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT).is_ok(),
            "non-durable config rollback must retain the staged credential"
        );
        assert!(
            dir.path().join(STAGED_PAIRING_FILE).exists(),
            "non-durable config rollback must retain the staged marker"
        );
    }

    #[tokio::test]
    async fn r11_url_only_save_preserves_pending_firewall_retirement_until_confirmed_enrol() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(
            dir.path(),
            "rev-initial",
            "https://hub.example.test:8443",
            false,
        );
        cfg.first_run_complete = true;
        write_config_atomic(dir.path(), &cfg).unwrap();

        let fw1 = Arc::new(crate::traits::FakeFirewall::new(true));
        fw1.set_failure(Some(crate::traits::FirewallError::ElevationCancelled(
            "elevation cancelled".to_owned(),
        )));
        let mut engines1 = test_engines().0;
        engines1.firewall = Arc::clone(&fw1) as Arc<dyn Firewall>;
        let app = DesktopApp::new(engines1, Arc::new(crate::events::NoopEventSink));
        app.startup(start_current(dir.path())).unwrap();

        // 1. Leave while firewall removal fails -> marker persists for rev A.
        let mut leave_vals = BTreeMap::new();
        leave_vals.insert("upstreamUrl".to_owned(), String::new());
        app.save_settings(&leave_vals).await.unwrap();
        let rev_a = read_pairing_file(dir.path()).unwrap().unwrap().revision;
        assert_eq!(
            read_firewall_retire_marker(dir.path())
                .unwrap()
                .expect("Leave must persist firewall marker")
                .revision,
            rev_a
        );

        // 2. URL-only save (nonempty URL, empty key, no worker, bypasses enroller) MUST NOT
        //    clear the pending firewall retirement marker; it must carry it to rev B.
        let mut url_only = BTreeMap::new();
        url_only.insert(
            "upstreamUrl".to_owned(),
            "https://hub.example.test:8443".to_owned(),
        );
        url_only.insert("upstreamKey".to_owned(), String::new());
        app.save_settings(&url_only).await.unwrap();
        let rev_b = read_pairing_file(dir.path()).unwrap().unwrap().revision;
        assert_ne!(rev_b, rev_a);
        let marker_b = read_firewall_retire_marker(dir.path()).unwrap().expect(
            "URL-only save without a confirmed worker must keep pending firewall retirement",
        );
        assert_eq!(
            marker_b.revision, rev_b,
            "marker must track rev B so restart retries removal"
        );
        app.shutdown().unwrap();

        // 3. Restart with a capable firewall provider: because rev B has no confirmed worker,
        //    startup MUST still recover and execute firewall removal!
        let fw2 = Arc::new(crate::traits::FakeFirewall::new(true));
        let mut engines2 = test_engines().0;
        engines2.firewall = Arc::clone(&fw2) as Arc<dyn Firewall>;
        let app2 = DesktopApp::new(engines2, Arc::new(crate::events::NoopEventSink));
        app2.startup(start_current(dir.path())).unwrap();
        app2.deliver_startup_effects().await;
        assert!(
            read_firewall_retire_marker(dir.path()).unwrap().is_none(),
            "marker must clear once firewall provider acknowledges removal"
        );
        assert_eq!(
            fw2.calls(),
            vec![format!(
                "remove_rule:{SERVER_COMMANDS_FIREWALL_RULE_ID}:rev={rev_b}"
            )],
            "restart must still remove the firewall rule for a URL-only follower with no worker"
        );
        app2.shutdown().unwrap();
    }

    #[test]
    fn r11_set_language_reports_published_on_post_publish_dir_sync_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let app = DesktopApp::new(test_engines().0, Arc::new(crate::events::NoopEventSink));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        // 1. Rejected write (invalid locale) reports published == false (no tray relabel).
        let (published_rejected, _err) = app
            .set_language_report_published("xx-not-a-locale", &[])
            .expect_err("invalid locale must be rejected");
        assert!(
            !published_rejected,
            "rejected language write must report published == false"
        );

        // 2. Post-publish durability error reports published == true and updates active_locale
        //    so the GUI shell can relabel the tray before propagating the error.
        let (published_sync_err, err) = {
            let _fail = FailConfigSyncAfterPublishGuard::enable();
            app.set_language_report_published("es", &[])
                .expect_err("post-publish dir sync error must still be returned")
        };
        assert!(
            published_sync_err,
            "post-publish dir sync error must report published == true: {err}"
        );
        assert_eq!(app.active_locale().as_deref(), Some("es"));
        app.shutdown().unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn r11b_save_settings_pairing_lock_wait_is_nonblocking_and_cancellable() {
        let dir = tempfile::TempDir::new().unwrap();
        let app = Arc::new(DesktopApp::new(
            test_engines().0,
            Arc::new(crate::events::NoopEventSink),
        ));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        let lock_path = dir.path().join(PAIRING_LOCK_FILE);
        let lock_file =
            cashpilot_desktop_runtime::crypto::open_regular_lock_file(&lock_path, true).unwrap();
        lock_file.lock().unwrap();
        let lock_held = Arc::new(AtomicBool::new(true));
        let lock_held_watchdog = Arc::clone(&lock_held);
        let watchdog = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            lock_held_watchdog.store(false, Ordering::SeqCst);
            let _ = lock_file.unlock();
            drop(lock_file);
        });

        let mut vals = BTreeMap::new();
        vals.insert("currency".to_owned(), "EUR".to_owned());
        let saver = Arc::clone(&app);
        let save_task = tokio::spawn(async move { saver.save_settings(&vals).await });

        // Yield on the single-threaded runtime while a background thread sends a signal after
        // 50ms. If save_settings blocks the async worker on flock(), this task will not wake
        // until the 600ms watchdog unlocks pairing.json.lock.
        let (tick_tx, tick_rx) = tokio::sync::oneshot::channel();
        let ticker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let _ = tick_tx.send(());
        });
        let _ = tick_rx.await;
        ticker.join().unwrap();
        assert!(
            lock_held.load(Ordering::SeqCst),
            "save_settings blocked the single-threaded Tokio executor while waiting on pairing.json.lock"
        );

        // Cancelling the app must unblock the pairing-lock wait while the lock is still held.
        app.cancel();
        let res = save_task.await.expect("save task must not panic");
        assert!(
            lock_held.load(Ordering::SeqCst),
            "save_settings must cancel before the external pairing lock is released"
        );
        let err = res.expect_err("cancelled save_settings must return an error");
        assert!(
            err.contains("app has stopped"),
            "unexpected cancellation error: {err}"
        );

        watchdog.join().unwrap();
        app.shutdown().unwrap();
    }

    #[test]
    fn r11b_interrupted_leave_writes_owned_record_even_with_preserved_legacy_marker() {
        struct FailDeleteTagged {
            inner: SharedSlots,
        }
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for FailDeleteTagged {
            fn get(&self, s: &str, a: &str) -> Result<Secret, KeychainError> {
                self.inner.get(s, a)
            }
            fn set(&self, s: &str, a: &str, v: &Secret) -> Result<(), KeychainError> {
                self.inner.set(s, a, v)
            }
            fn delete(&self, _s: &str, _a: &str) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("delete failed".to_owned()))
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(dir.path(), "rev-old", "https://a.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        assert!(!owner.is_empty());

        let (mut cfg, _) = load_config(dir.path()).unwrap();
        cfg.pairing_revision = "rev-next".to_owned();
        cfg.upstream_url.clear();
        cfg.mode = "lead".to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();

        let tagged = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-old",
            worker: "wk-old",
            enrolment: "",
            owner: &owner,
        })
        .unwrap();
        let kc = FailDeleteTagged {
            inner: SharedSlots::with(ACCOUNT_PAIRING, &tagged),
        };

        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .expect("interrupted Leave must complete")
            .expect("interrupted Leave must return a recovery record");
        assert_eq!(rec.revision, "rev-next");

        let owned = read_owned_retire_markers(dir.path()).unwrap();
        assert!(
            owned
                .iter()
                .any(|r| r.account == ACCOUNT_PAIRING && r.revision == "rev-old"),
            "interrupted Leave must persist an owned-slot retirement record even when a legacy marker is preserved (found {} records)",
            owned.len()
        );
    }

    #[test]
    fn r11b_legacy_single_object_owned_marker_is_read_and_retired() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        let dir = tempfile::TempDir::new().unwrap();
        let _cfg = seed_pairing(dir.path(), "rev-a", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        let old = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-old",
            worker: "wk-old",
            enrolment: "",
            owner: &owner,
        })
        .unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &old);
        // r10 on-disk format: one JSON object, not an array.
        let single = format!(
            "{{\"account\":\"{ACCOUNT_PAIRING_ALT}\",\"fallback\":\"{FALLBACK_PAIRING_ALT}\",\"revision\":\"rev-old\",\"owner\":{}}}",
            serde_json::to_string(&owner).unwrap()
        );
        write_secret(
            &FallbackOnly,
            dir.path(),
            OWNED_RETIRE_FILE,
            OWNED_RETIRE_FILE,
            &Secret::new(single),
        )
        .unwrap();
        let recs = read_owned_retire_markers(dir.path()).unwrap();
        assert_eq!(
            recs.len(),
            1,
            "old single-object marker must read as one record"
        );
        assert_eq!(recs[0].revision, "rev-old");
        let _ = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(
            matches!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT),
                Err(KeychainError::NotFound)
            ),
            "old single-object marker must still retire its slot"
        );
        assert!(!dir.path().join(OWNED_RETIRE_FILE).exists());
    }

    #[test]
    fn r11b_failed_leave_restores_prior_owned_list_exactly() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-a", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        let kc = FallbackOnly;
        let prior = vec![PendingOwnedRetire {
            account: ACCOUNT_PAIRING_ALT.to_owned(),
            fallback: FALLBACK_PAIRING_ALT.to_owned(),
            revision: "rev-old".to_owned(),
            owner,
            check_legacy_notice: false,
        }];
        write_owned_retire_markers(dir.path(), &prior).unwrap();
        let before = std::fs::read(dir.path().join(OWNED_RETIRE_FILE)).unwrap();
        publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-a",
            "",
            "",
            "",
            true,
            |_p, _b| Err("injected pairing.json failure".to_owned()),
        )
        .expect_err("pairing.json failure must fail the Leave");
        let after = read_owned_retire_markers(dir.path()).unwrap();
        assert_eq!(
            after.len(),
            1,
            "rollback must restore the prior list, not add or drop"
        );
        assert_eq!(after[0].revision, "rev-old");
        let after_bytes = std::fs::read(dir.path().join(OWNED_RETIRE_FILE)).unwrap();
        assert_eq!(before, after_bytes, "restored list must be byte-identical");
    }

    #[test]
    fn r11b_interrupted_leave_appends_to_prior_owned_retire_list() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(dir.path(), "rev-a", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        let prior = vec![PendingOwnedRetire {
            account: ACCOUNT_PAIRING_ALT.to_owned(),
            fallback: FALLBACK_PAIRING_ALT.to_owned(),
            revision: "rev-older".to_owned(),
            owner,
            check_legacy_notice: false,
        }];
        write_owned_retire_markers(dir.path(), &prior).unwrap();

        // Advance config.json to an interrupted Leave (rev-b) while pairing.json is still rev-a.
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        cfg.pairing_revision = "rev-b".to_owned();
        cfg.upstream_url.clear();
        cfg.mode = "lead".to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();

        let kc = FallbackOnly;
        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .expect("interrupted Leave must complete")
            .expect("interrupted Leave must return a recovery record");
        assert_eq!(rec.revision, "rev-b");

        let recs = read_owned_retire_markers(dir.path()).unwrap();
        let revs: Vec<&str> = recs.iter().map(|r| r.revision.as_str()).collect();
        assert_eq!(
            revs,
            vec!["rev-older", "rev-a"],
            "interrupted Leave must append rev-a without overwriting rev-older"
        );
    }

    #[test]
    fn r11b_partial_owned_retirement_rewrites_remaining_list() {
        struct PerAccountBackend;
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for PerAccountBackend {
            fn get(&self, _s: &str, a: &str) -> Result<Secret, KeychainError> {
                if a == ACCOUNT_PAIRING {
                    Err(KeychainError::NotFound)
                } else {
                    Err(KeychainError::Unavailable("locked".to_owned()))
                }
            }
            fn set(&self, _s: &str, _a: &str, _v: &Secret) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("locked".to_owned()))
            }
            fn delete(&self, _s: &str, _a: &str) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("locked".to_owned()))
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let records = vec![
            PendingOwnedRetire {
                account: ACCOUNT_PAIRING.to_owned(),
                fallback: FALLBACK_PAIRING.to_owned(),
                revision: "rev-done".to_owned(),
                owner: owner.clone(),
                check_legacy_notice: false,
            },
            PendingOwnedRetire {
                account: ACCOUNT_PAIRING_ALT.to_owned(),
                fallback: FALLBACK_PAIRING_ALT.to_owned(),
                revision: "rev-pending".to_owned(),
                owner: owner.clone(),
                check_legacy_notice: false,
            },
        ];
        write_owned_retire_markers(dir.path(), &records).unwrap();
        let guard = lock_account_keychain(&Ok(None)).unwrap();
        let remaining = recover_owned_retirement_with_lock(
            &guard,
            dir.path(),
            &PerAccountBackend,
            &records,
            &owner,
            &[],
        );
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].revision, "rev-pending");
        let on_disk = read_owned_retire_markers(dir.path()).unwrap();
        assert_eq!(
            on_disk.len(),
            1,
            "partial retirement must rewrite the marker file with only the unresolved record"
        );
        assert_eq!(on_disk[0].revision, "rev-pending");
    }

    #[test]
    fn r11b_non_durable_leave_rollback_retains_all_recovery_markers() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-a", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        // Untagged legacy entry + failing set/delete forces legacy, owned, and firewall markers.
        struct ReadOnlyLegacy {
            raw: String,
        }
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for ReadOnlyLegacy {
            fn get(&self, _s: &str, a: &str) -> Result<Secret, KeychainError> {
                if a == ACCOUNT_PAIRING {
                    Ok(Secret::new(self.raw.clone()))
                } else {
                    Err(KeychainError::NotFound)
                }
            }
            fn set(&self, _s: &str, _a: &str, _v: &Secret) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("read-only".to_owned()))
            }
            fn delete(&self, _s: &str, _a: &str) -> Result<(), KeychainError> {
                Err(KeychainError::Unavailable("read-only".to_owned()))
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }
        let kc = ReadOnlyLegacy {
            raw: untagged_credential("rev-a"),
        };

        let _err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            true,
            &mut cfg,
            "rev-a",
            "",
            "",
            "",
            true,
            |_p, _b| {
                FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(true));
                Err("injected pairing.json failure".to_owned())
            },
        )
        .expect_err("failed Leave with non-durable rollback must error");
        FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(false));

        let owned = read_owned_retire_markers(dir.path()).unwrap();
        assert!(
            owned
                .iter()
                .any(|r| r.revision == "rev-a" && r.owner == owner),
            "non-durable rollback must retain owned retirement marker"
        );
        assert!(
            read_firewall_retire_marker(dir.path()).unwrap().is_some(),
            "non-durable rollback must retain firewall retirement marker"
        );
    }

    #[test]
    fn r11b_startup_recovers_after_non_durable_rollback() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-a", "https://hub.example.test:8443", false);
        let kc = SharedSlots::default();
        let _ = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-a",
            "https://hub.example.test:8443",
            "",
            "wk-b",
            false,
            |_p, _b| {
                FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(true));
                Err("injected".to_owned())
            },
        )
        .expect_err("must fail");
        FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(false));
        assert!(kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT).is_ok());
        // Config on disk names rev-a again (rename landed). Startup must roll the
        // orphan staged slot back and drop its marker.
        let rec =
            complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(rec.is_none());
        assert!(
            matches!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT),
                Err(KeychainError::NotFound)
            ),
            "startup must roll back the orphan staged credential"
        );
        assert!(!dir.path().join(STAGED_PAIRING_FILE).exists());
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-a"
        );
    }

    #[test]
    fn r11b_interrupted_url_only_publication_carries_firewall_marker_and_enrol_verify_clears_it() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(dir.path(), "rev-left", "", false);
        write_firewall_retire_marker(dir.path(), "rev-left", SERVER_COMMANDS_FIREWALL_RULE_ID)
            .unwrap();

        // 1. Interrupted URL-only publication (no worker in slot) must carry the marker to rev-url.
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        cfg.pairing_revision = "rev-url".to_owned();
        cfg.upstream_url = "https://hub.example.test:8443".to_owned();
        cfg.mode = "follower".to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();

        // A URL-only publication stages a keyless credential for its revision, tagged
        // with this folder (Go `pairing.go:97-101`), which proves it to the recovery.
        let url_only_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-url",
            worker: "",
            enrolment: "",
            owner: &pairing_owner_id(dir.path()),
        })
        .unwrap();
        let kc_empty = SharedSlots::with(ACCOUNT_PAIRING_ALT, &url_only_cred);
        let rec = complete_interrupted_publication_locked(dir.path(), &kc_empty, &Ok(None), true)
            .expect("interrupted URL-only publication must complete")
            .expect("interrupted URL-only publication must return recovery");
        assert_eq!(rec.revision, "rev-url");
        assert!(
            rec.retire_firewall,
            "interrupted URL-only publication without a worker must still require firewall retirement"
        );
        let carried = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("firewall marker must be carried forward, not cleared, on URL-only completion");
        assert_eq!(carried.revision, "rev-url");

        // 2. Confirmed enrol verify with a live worker must clear the pending firewall marker.
        let owner = pairing_owner_id(dir.path());
        let joined_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-joined",
            worker: "wk-live",
            enrolment: "",
            owner: &owner,
        })
        .unwrap();
        let kc_joined = SharedSlots::with(ACCOUNT_PAIRING, &joined_cred);
        let _ = seed_pairing(
            dir.path(),
            "rev-joined",
            "https://hub.example.test:8443",
            false,
        );
        let req = JoinRequest {
            url: "https://hub.example.test:8443".to_owned(),
            key: "key-123".to_owned(),
            block: String::new(),
        };
        verify_enrolled_pairing_locked(dir.path(), &kc_joined, &req, None, "rev-joined")
            .expect("confirmed worker enrolment must verify");
        assert!(
            read_firewall_retire_marker(dir.path()).unwrap().is_none(),
            "verify_enrolled_pairing_locked with a confirmed worker must clear the pending firewall marker"
        );
    }

    #[test]
    fn r11b_clear_pairing_credential_removes_fallback_across_all_error_arms() {
        struct ErroringKeychain {
            mode: &'static str,
            raw: String,
        }
        impl Keychain for ErroringKeychain {
            fn get(
                &self,
                _service: &str,
                _account: &str,
            ) -> Result<Secret, crate::traits::KeychainError> {
                match self.mode {
                    "unknown" => Err(crate::traits::KeychainError::LockedOrDenied(
                        "keychain locked".to_owned(),
                    )),
                    "delete_fail" | "owner_unknown" => Ok(Secret::new(self.raw.clone())),
                    _ => Err(crate::traits::KeychainError::Unavailable(
                        "unavailable".to_owned(),
                    )),
                }
            }
            fn set(
                &self,
                _service: &str,
                _account: &str,
                _value: &Secret,
            ) -> Result<(), crate::traits::KeychainError> {
                Ok(())
            }
            fn delete(
                &self,
                _service: &str,
                _account: &str,
            ) -> Result<(), crate::traits::KeychainError> {
                Err(crate::traits::KeychainError::Unavailable(
                    "keychain delete refused".to_owned(),
                ))
            }
            fn is_always_present(&self) -> bool {
                false
            }
            fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
                Ok(None)
            }
        }

        // 1. SlotOwnership::Unknown (unreadable shared entry) removes fallback and returns Err.
        let dir1 = tempfile::TempDir::new().unwrap();
        let _ = pairing_owner_id(dir1.path());
        let fb1 = dir1.path().join(FALLBACK_PAIRING);
        std::fs::write(&fb1, "fallback-secret").unwrap();
        let kc1 = ErroringKeychain {
            mode: "unknown",
            raw: String::new(),
        };
        let err1 = clear_pairing_credential(dir1.path(), &kc1, false).unwrap_err();
        assert!(err1.contains("cannot be read"), "unexpected err: {err1}");
        assert!(!fb1.exists(), "fallback must be removed on Unknown");

        // 2. SlotOwnership::Ours + backend.delete error removes fallback and returns Err.
        let dir2 = tempfile::TempDir::new().unwrap();
        let owner2 = pairing_owner_id(dir2.path());
        let fb2 = dir2.path().join(FALLBACK_PAIRING);
        std::fs::write(&fb2, "fallback-secret").unwrap();
        let raw2 = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-2",
            worker: "wk-2",
            enrolment: "",
            owner: &owner2,
        })
        .unwrap();
        let kc2 = ErroringKeychain {
            mode: "delete_fail",
            raw: raw2,
        };
        let err2 = clear_pairing_credential(dir2.path(), &kc2, false).unwrap_err();
        assert!(err2.contains("failed to delete"), "unexpected err: {err2}");
        assert!(!fb2.exists(), "fallback must be removed on delete error");

        // 3. SlotOwnership::OwnerUnknown (unreadable .client_id) removes fallback and returns Err.
        let dir3 = tempfile::TempDir::new().unwrap();
        let cid3 = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir3.path());
        std::fs::create_dir_all(cid3.parent().unwrap()).unwrap();
        std::fs::write(&cid3, "not json").unwrap();
        let fb3 = dir3.path().join(FALLBACK_PAIRING);
        std::fs::write(&fb3, "fallback-secret").unwrap();
        let kc3 = ErroringKeychain {
            mode: "owner_unknown",
            raw: untagged_credential("rev-3"),
        };
        let err3 = clear_pairing_credential(dir3.path(), &kc3, false).unwrap_err();
        assert!(
            err3.contains("owner ID is unreadable"),
            "unexpected err: {err3}"
        );
        assert!(!fb3.exists(), "fallback must be removed on OwnerUnknown");

        // 4. Fallback removal failure is appended to the returned Err text.
        let dir4 = tempfile::TempDir::new().unwrap();
        let _ = pairing_owner_id(dir4.path());
        let fb4 = dir4.path().join(FALLBACK_PAIRING);
        std::fs::create_dir_all(fb4.join("nested")).unwrap();
        let err4 = clear_pairing_credential(dir4.path(), &kc1, false).unwrap_err();
        assert!(
            err4.contains("cannot be read") && err4.contains("failed to remove fallback file"),
            "fallback removal error must be surfaced in Err: {err4}"
        );
    }

    #[test]
    fn r11b_leave_with_unreadable_owner_refuses_locked_keychain_and_allows_empty_slot() {
        struct LockOnSecondRead {
            first_raw: String,
            calls: std::sync::atomic::AtomicUsize,
        }
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for LockOnSecondRead {
            fn get(&self, _s: &str, _a: &str) -> Result<Secret, KeychainError> {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(Secret::new(self.first_raw.clone()))
                } else {
                    Err(KeychainError::LockedOrDenied("locked".to_owned()))
                }
            }
            fn set(&self, _s: &str, _a: &str, _v: &Secret) -> Result<(), KeychainError> {
                Err(KeychainError::LockedOrDenied("locked".to_owned()))
            }
            fn delete(&self, _s: &str, _a: &str) -> Result<(), KeychainError> {
                Err(KeychainError::LockedOrDenied("locked".to_owned()))
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        // 1. Keychain locks between legacy adoption (NotNeeded on tagged entry) and the
        //    owned-slot check: live Leave with unreadable owner must refuse (M4c).
        let dir1 = tempfile::TempDir::new().unwrap();
        let mut cfg1 = seed_pairing(dir1.path(), "rev-1", "https://hub.example.test:8443", false);
        let owner1 = pairing_owner_id(dir1.path());
        let tagged1 = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-1",
            enrolment: "",
            owner: &owner1,
        })
        .unwrap();
        let cid1 = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir1.path());
        std::fs::write(&cid1, "not json").unwrap();
        assert!(pairing_owner_id(dir1.path()).is_empty());
        let kc1 = LockOnSecondRead {
            first_raw: tagged1,
            calls: std::sync::atomic::AtomicUsize::new(0),
        };
        let err = publish_pairing_locked_with(
            dir1.path(),
            &kc1,
            &Ok(None),
            false,
            &mut cfg1,
            "rev-1",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect_err("Leave with unreadable owner and locked keychain must be refused");
        assert!(
            err.contains("owned pairing slot retirement") && err.contains("data/.client_id"),
            "unexpected err: {err}"
        );

        // 2. Empty shared slot + unreadable owner must still allow Leave (P4).
        let dir2 = tempfile::TempDir::new().unwrap();
        let mut cfg2 = seed_pairing(dir2.path(), "rev-1", "https://hub.example.test:8443", false);
        let kc2 = SharedSlots::default();
        let cid2 = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir2.path());
        std::fs::create_dir_all(cid2.parent().unwrap()).unwrap();
        std::fs::write(&cid2, "not json").unwrap();
        assert!(pairing_owner_id(dir2.path()).is_empty());
        let rev = publish_pairing_locked_with(
            dir2.path(),
            &kc2,
            &Ok(None),
            false,
            &mut cfg2,
            "rev-1",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("Leave with an empty shared slot must not be blocked by an unreadable owner");
        assert_eq!(
            read_pairing_file(dir2.path()).unwrap().unwrap().revision,
            rev
        );
    }

    #[test]
    fn r12_copied_folder_cannot_adopt_or_delete_untagged_legacy_entry_and_leave_reports_notice() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        let orig_dir = tempfile::TempDir::new().unwrap();
        let copy_dir = tempfile::TempDir::new().unwrap();
        seed_pairing(
            orig_dir.path(),
            "rev-go-1",
            "https://hub.example.test:8443",
            false,
        );
        let mut copy_cfg = seed_pairing(
            copy_dir.path(),
            "rev-go-1",
            "https://hub.example.test:8443",
            false,
        );
        // Copy has its own private fallback file; OS keychain holds the untagged Go entry.
        let copy_fb = copy_dir.path().join(FALLBACK_PAIRING);
        let untagged = untagged_credential("rev-go-1");
        std::fs::write(&copy_fb, &untagged).unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &untagged);

        // 1. Starting recovery in the copied folder first must NEVER tag/adopt the untagged entry.
        let _ = complete_interrupted_publication_locked(copy_dir.path(), &kc, &Ok(None), false)
            .unwrap();
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING).as_deref(),
            Some(untagged.as_str()),
            "starting copied folder must not tag or modify untagged legacy shared entry"
        );

        // 2. Leave in the copied folder removes its private fallback, advances pairing.json
        //    and config.json, leaves the untagged shared entry untouched, and reports a notice
        //    documenting manual removal.
        let (rev_after, notice) = publish_pairing_locked_with_report(
            copy_dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut copy_cfg,
            "rev-go-1",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("Leave must complete even with an untagged legacy shared entry");
        assert_ne!(rev_after, "rev-go-1");
        assert!(
            !copy_fb.exists(),
            "Leave must still remove this folder's private fallback"
        );
        assert_eq!(
            read_pairing_file(copy_dir.path())
                .unwrap()
                .unwrap()
                .revision,
            rev_after
        );
        assert_eq!(
            kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING).unwrap().expose(),
            untagged,
            "copied folder's Leave must NEVER delete the original's untagged legacy shared entry"
        );
        let notice = notice.expect("Leave must report the untouched untagged legacy entry");
        assert!(
            notice.contains(ACCOUNT_PAIRING) && notice.contains("manually"),
            "notice must identify the entry and document manual removal: {notice}"
        );
        if cfg!(target_os = "macos") {
            assert!(notice.contains("Account field"), "{notice}");
            assert!(
                notice.contains(&format!("whose Account is {ACCOUNT_PAIRING}.")),
                "{notice}"
            );
        }
    }

    #[test]
    fn r12_unreadable_worker_state_preserves_firewall_marker_without_retargeting_or_scheduling() {
        // 1. Startup matched-revision path: enrolled successor rev-2 has a pending marker
        //    from an older Leave (rev-1), and keychain is temporarily unreadable.
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(dir.path(), "rev-2", "https://hub.example.test:8443", false);
        write_firewall_retire_marker(dir.path(), "rev-1", SERVER_COMMANDS_FIREWALL_RULE_ID)
            .unwrap();

        let rec =
            complete_interrupted_publication_locked(dir.path(), &FallbackOnly, &Ok(None), true)
                .expect("unknown worker state must not error startup");
        assert!(
            rec.is_none(),
            "unknown worker state must NOT schedule firewall removal"
        );
        let marker = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("unknown worker state must preserve existing firewall marker");
        assert_eq!(
            marker.revision, "rev-1",
            "unknown worker state must NOT retarget marker revision to successor rev-2"
        );

        // 2. Interrupted publication path: marker names prev revision rev-2, and config
        //    advanced to follower rev-3 while keychain is unreadable; must complete
        //    pairing.json without retargeting rev-2 -> rev-3 or scheduling removal.
        write_firewall_retire_marker(dir.path(), "rev-2", SERVER_COMMANDS_FIREWALL_RULE_ID)
            .unwrap();
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        cfg.pairing_revision = "rev-3".to_owned();
        cfg.upstream_url = "https://hub.example.test:8443".to_owned();
        cfg.mode = "follower".to_owned();
        write_config_atomic(dir.path(), &cfg).unwrap();
        // The publication staged its keyless credential in this folder's file, which
        // proves it; the keychain still cannot say whether a worker exists.
        std::fs::write(
            dir.path().join(FALLBACK_PAIRING_ALT),
            serde_json::to_string(&OwnedPairingCredential {
                revision: "rev-3",
                worker: "",
                enrolment: "",
                owner: &pairing_owner_id(dir.path()),
            })
            .unwrap(),
        )
        .unwrap();

        let rec2 =
            complete_interrupted_publication_locked(dir.path(), &FallbackOnly, &Ok(None), true)
                .expect("interrupted publication with unknown worker must complete")
                .expect("interrupted publication must return recovery");
        assert_eq!(rec2.revision, "rev-3");
        assert!(
            !rec2.retire_firewall,
            "interrupted follower publication with unknown worker state must NOT schedule firewall removal"
        );
        let marker2 = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("marker must be preserved untouched on unknown worker state");
        assert_eq!(
            marker2.revision, "rev-2",
            "interrupted publication with unknown worker must NOT retarget marker to rev-3"
        );
    }

    #[test]
    fn r12_clearing_enrolment_key_while_keeping_worker_journals_old_slot_retirement() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        struct ToggleDeleteFail {
            inner: SharedSlots,
            fail_delete: AtomicBool,
        }
        impl cashpilot_desktop_runtime::keychain::KeychainBackend for ToggleDeleteFail {
            fn get(&self, s: &str, a: &str) -> Result<Secret, KeychainError> {
                self.inner.get(s, a)
            }
            fn set(&self, s: &str, a: &str, v: &Secret) -> Result<(), KeychainError> {
                self.inner.set(s, a, v)
            }
            fn delete(&self, s: &str, a: &str) -> Result<(), KeychainError> {
                if self.fail_delete.load(Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("delete failed".to_owned()));
                }
                self.inner.delete(s, a)
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        let old_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-keep",
            enrolment: "secret-enrol-key",
            owner: &owner,
        })
        .unwrap();
        let kc = ToggleDeleteFail {
            inner: SharedSlots::with(ACCOUNT_PAIRING, &old_cred),
            fail_delete: AtomicBool::new(true),
        };

        // Clear enrolment key while preserving worker on the same server (not Leave).
        let rev2 = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            "https://hub.example.test:8443",
            "",
            "wk-keep",
            false,
            write_file_atomic,
        )
        .expect("clearing enrolment key while keeping worker must succeed");
        assert_ne!(rev2, "rev-1");

        // Post-commit delete failed, so old slot must be journaled in .pairing-owned-retire.json.
        let pending = read_owned_retire_markers(dir.path()).unwrap();
        assert!(
            pending
                .iter()
                .any(|r| r.account == ACCOUNT_PAIRING && r.revision == "rev-1"),
            "clearing enrolment key must journal old slot retirement"
        );

        // Once delete recovers, startup retires old slot without touching the new worker slot.
        kc.fail_delete.store(false, Ordering::SeqCst);
        let _ = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(
            matches!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING),
                Err(KeychainError::NotFound)
            ),
            "recovery must delete old slot holding cleared enrolment key"
        );
        let new_raw = kc
            .get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT)
            .expect("new slot with preserved worker must remain intact");
        assert!(
            new_raw.expose().contains("wk-keep"),
            "preserved worker must remain in active slot"
        );
    }

    #[test]
    fn r13b_clearing_enrolment_key_with_unreadable_owner_is_refused_for_a_tagged_slot() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let old_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-keep",
            enrolment: "secret-enrol-key",
            owner: "some-owner@/some/folder",
        })
        .unwrap();
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &old_cred);
        let cid = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path());
        std::fs::create_dir_all(cid.parent().unwrap()).unwrap();
        std::fs::write(&cid, "not json").unwrap();
        assert!(pairing_owner_id(dir.path()).is_empty());

        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            "https://hub.example.test:8443",
            "",
            "wk-keep",
            false,
            write_file_atomic,
        )
        .expect_err("clearing the enrolment key with an unreadable owner must be refused");
        assert!(
            err.contains("cannot record owned pairing slot retirement"),
            "unexpected error: {err}"
        );
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING).as_deref(),
            Some(old_cred.as_str()),
            "the tagged slot holding the enrolment key must stay as it was"
        );
        assert!(
            read_owned_retire_markers(dir.path()).unwrap().is_empty(),
            "a refused save must not write a retirement record"
        );
        let (after, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            after.pairing_revision, "rev-1",
            "a refused save must not advance the revision"
        );
    }

    #[test]
    fn r12_owned_retire_ledger_rejects_oversized_append_without_corrupting_existing_ledger() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        // Seed a valid small ledger first.
        let initial = vec![PendingOwnedRetire {
            account: ACCOUNT_PAIRING.to_owned(),
            fallback: FALLBACK_PAIRING.to_owned(),
            revision: "rev-initial".to_owned(),
            owner: owner.clone(),
            check_legacy_notice: false,
        }];
        write_owned_retire_markers(dir.path(), &initial).unwrap();

        // Build an oversized ledger (> 64 KiB) and verify writer rejects it before touching disk.
        let mut oversized = initial.clone();
        for i in 0..600 {
            oversized.push(PendingOwnedRetire {
                account: ACCOUNT_PAIRING_ALT.to_owned(),
                fallback: FALLBACK_PAIRING_ALT.to_owned(),
                revision: format!("rev-overflow-{i:04}-{}", "x".repeat(80)),
                owner: owner.clone(),
                check_legacy_notice: false,
            });
        }
        let err = write_owned_retire_markers(dir.path(), &oversized)
            .expect_err("oversized retirement ledger must be rejected before replacing disk file");
        assert!(
            err.contains("64 KiB"),
            "error must cite the 64 KiB reader limit: {err}"
        );

        // Existing ledger on disk must still be readable and intact.
        let on_disk = read_owned_retire_markers(dir.path()).unwrap();
        assert_eq!(on_disk.len(), 1);
        assert_eq!(on_disk[0].revision, "rev-initial");
    }

    #[test]
    fn r12_clear_pairing_credential_removes_fallback_when_account_lock_fails() {
        struct BadLockKeychain(SharedSlots);
        impl Keychain for BadLockKeychain {
            fn get(
                &self,
                service: &str,
                account: &str,
            ) -> Result<Secret, crate::traits::KeychainError> {
                cashpilot_desktop_runtime::keychain::KeychainBackend::get(&self.0, service, account)
                    .map_err(Into::into)
            }
            fn set(
                &self,
                service: &str,
                account: &str,
                value: &Secret,
            ) -> Result<(), crate::traits::KeychainError> {
                cashpilot_desktop_runtime::keychain::KeychainBackend::set(
                    &self.0, service, account, value,
                )
                .map_err(Into::into)
            }
            fn delete(
                &self,
                service: &str,
                account: &str,
            ) -> Result<(), crate::traits::KeychainError> {
                cashpilot_desktop_runtime::keychain::KeychainBackend::delete(
                    &self.0, service, account,
                )
                .map_err(Into::into)
            }
            fn is_always_present(&self) -> bool {
                false
            }
            fn account_lock_path(&self) -> Result<Option<PathBuf>, String> {
                Err("account lock dir unreadable".to_owned())
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let fb = dir.path().join(FALLBACK_PAIRING);
        std::fs::write(&fb, "private-fallback-secret").unwrap();
        let shared = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-1",
            enrolment: "",
            owner: &owner,
        })
        .unwrap();
        let kc = BadLockKeychain(SharedSlots::with(ACCOUNT_PAIRING, &shared));

        let err = clear_pairing_credential(dir.path(), &kc, false)
            .expect_err("account lock failure must still return Err");
        assert!(
            err.contains("account lock dir unreadable"),
            "lock error must be preserved: {err}"
        );
        assert!(
            !fb.exists(),
            "private fallback file must still be removed when account lock fails"
        );
        assert_eq!(
            kc.0.entry(ACCOUNT_PAIRING).as_deref(),
            Some(shared.as_str()),
            "shared keychain entry must remain untouched when account lock fails"
        );
    }

    #[test]
    fn r12_staged_recovery_retains_credential_when_dir_sync_fails() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-a", "https://hub.example.test:8443", false);
        let kc = SharedSlots::default();
        let _ = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-a",
            "https://hub.example.test:8443",
            "",
            "wk-b",
            false,
            |_p, _b| {
                FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(true));
                Err("injected".to_owned())
            },
        )
        .expect_err("must fail");
        FAIL_CONFIG_SYNC_AFTER_PUBLISH.with(|f| f.set(false));

        // While app_dir sync fails, recovery must retain BOTH staged credential and marker.
        {
            let _fail_sync = FailRecoveryDirSyncGuard::enable();
            let rec =
                complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
            assert!(rec.is_none());
            assert!(
                kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT).is_ok(),
                "staged credential must be retained when recovery dir sync fails"
            );
            assert!(
                dir.path().join(STAGED_PAIRING_FILE).exists(),
                "staged marker must be retained when recovery dir sync fails"
            );
        }

        // Once app_dir sync succeeds, recovery cleans up both.
        let _ = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(matches!(
            kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING_ALT),
            Err(KeychainError::NotFound)
        ));
        assert!(!dir.path().join(STAGED_PAIRING_FILE).exists());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn r12_save_settings_config_lock_wait_is_cancellable_and_deliver_firewall_nonblocking() {
        let dir = tempfile::TempDir::new().unwrap();
        let fw = Arc::new(crate::traits::FakeFirewall::new(true));
        let mut engines = test_engines().0;
        engines.firewall = Arc::clone(&fw) as Arc<dyn Firewall>;
        let app = Arc::new(DesktopApp::new(
            engines,
            Arc::new(crate::events::NoopEventSink),
        ));
        app.startup(StartupOptions::new(dir.path())).unwrap();

        // Hold ONLY config.json.lock (NOT pairing.json.lock) to test F1c.
        let cfg_lock_path = dir.path().join(CONFIG_LOCK_FILE);
        let cfg_lock =
            cashpilot_desktop_runtime::crypto::open_regular_lock_file(&cfg_lock_path, true)
                .unwrap();
        cfg_lock.lock().unwrap();
        let lock_held = Arc::new(AtomicBool::new(true));
        let lock_held_wd = Arc::clone(&lock_held);
        let watchdog = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            lock_held_wd.store(false, Ordering::SeqCst);
            let _ = cfg_lock.unlock();
            drop(cfg_lock);
        });

        let mut vals = BTreeMap::new();
        vals.insert("currency".to_owned(), "EUR".to_owned());
        let saver = Arc::clone(&app);
        let save_task = tokio::spawn(async move { saver.save_settings(&vals).await });

        let (tick_tx, tick_rx) = tokio::sync::oneshot::channel();
        let ticker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let _ = tick_tx.send(());
        });
        let _ = tick_rx.await;
        ticker.join().unwrap();
        assert!(
            lock_held.load(Ordering::SeqCst),
            "save_settings blocked the single-threaded runtime while waiting on config.json.lock"
        );

        app.cancel();
        let res = save_task.await.expect("save task must not panic");
        assert!(
            lock_held.load(Ordering::SeqCst),
            "config.json.lock wait must cancel promptly before the external lock is released (F1c)"
        );
        let err = res.expect_err("cancelled save_settings must return Err");
        assert!(err.contains("app has stopped"), "unexpected err: {err}");

        watchdog.join().unwrap();
        app.shutdown().unwrap();
    }

    #[test]
    fn r12_no_lock_owned_retirement_keeps_record_becoming_ours() {
        let old_dir = tempfile::TempDir::new().unwrap();
        let new_dir = tempfile::TempDir::new().unwrap();
        let old_owner = pairing_owner_id(old_dir.path());
        let old_cid =
            cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(old_dir.path());
        let new_cid =
            cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(new_dir.path());
        std::fs::create_dir_all(new_cid.parent().unwrap()).unwrap();
        std::fs::copy(&old_cid, &new_cid).unwrap();
        let new_owner = pairing_owner_id(new_dir.path());

        // Remove old_dir's client_id so `old_owner` is now classified as `Ours` from `new_dir`.
        std::fs::remove_file(&old_cid).unwrap();
        assert!(matches!(
            classify_marker_owner(&old_owner, &new_owner),
            MarkerOwnership::Ours
        ));

        let records = vec![
            PendingOwnedRetire {
                account: ACCOUNT_PAIRING.to_owned(),
                fallback: FALLBACK_PAIRING.to_owned(),
                revision: "rev-became-ours".to_owned(),
                owner: old_owner,
                check_legacy_notice: false,
            },
            PendingOwnedRetire {
                account: ACCOUNT_PAIRING_ALT.to_owned(),
                fallback: FALLBACK_PAIRING_ALT.to_owned(),
                revision: "rev-foreign".to_owned(),
                owner: "different-client@/some/other/path".to_owned(),
                check_legacy_notice: false,
            },
        ];
        let kept = filter_preserved_owned_records(records, &new_owner, &[]);
        let revs: Vec<&str> = kept.iter().map(|r| r.revision.as_str()).collect();
        assert_eq!(
            revs,
            vec!["rev-became-ours"],
            "no-lock filter must retain records classified as Ours alongside Preserve and drop Foreign"
        );
    }

    #[test]
    fn review_upgrade_two_publications_after_go_install() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-go", "https://a.example.test:8443", true);
        let untagged = untagged_credential("rev-go");
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &untagged);
        let rev1 = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-go",
            "https://b.example.test:8443",
            "en-b",
            "",
            false,
            write_file_atomic,
        )
        .expect("first publication after the upgrade");
        let rev2 = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            &rev1,
            "https://c.example.test:8443",
            "en-c",
            "",
            false,
            write_file_atomic,
        )
        .expect("second publication after upgrade must succeed via private fallback");
        assert_ne!(rev2, rev1);
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT).as_deref(),
            Some(untagged.as_str()),
            "untagged Go entry must stay byte-identical"
        );
    }

    #[test]
    fn review_upgrade_leave_then_rejoin() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(dir.path(), "rev-go", "https://a.example.test:8443", true);
        let untagged = untagged_credential("rev-go");
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &untagged);
        let rev1 = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-go",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("Leave after the upgrade");
        let rev2 = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            &rev1,
            "https://c.example.test:8443",
            "en-c",
            "",
            false,
            write_file_atomic,
        )
        .expect("rejoin after upgrade + Leave must succeed via private fallback");
        assert_ne!(rev2, rev1);
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT).as_deref(),
            Some(untagged.as_str()),
            "untagged Go entry must stay byte-identical"
        );
    }

    #[test]
    fn r12b_publish_pairing_credential_routes_untagged_slot_to_fallback() {
        let dir = tempfile::TempDir::new().unwrap();
        let untagged = untagged_credential("rev-go");
        let kc = FakeKeychain::default();
        crate::traits::Keychain::set(
            &kc,
            KEYRING_SERVICE,
            ACCOUNT_PAIRING,
            &Secret::new(untagged.clone()),
        )
        .unwrap();
        publish_pairing_credential(dir.path(), &kc, false, "rev-new", "wk-new", "en-new")
            .expect("publish_pairing_credential must route untagged slot to private fallback");
        assert_eq!(
            crate::traits::Keychain::get(&kc, KEYRING_SERVICE, ACCOUNT_PAIRING)
                .unwrap()
                .expose(),
            untagged,
            "untagged shared entry must remain byte-identical"
        );
        let fb = std::fs::read_to_string(dir.path().join(FALLBACK_PAIRING)).unwrap();
        assert!(fb.contains("rev-new") && fb.contains("wk-new"));
    }

    #[test]
    fn r12b_read_pairing_owned_accepts_ours_and_untagged_and_falls_back_on_foreign() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let owner = pairing_owner_id(dir.path());
        let kc = FakeKeychain::default();

        // 1. Entry tagged as ours is accepted.
        let ours = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-ours",
            enrolment: "en-ours",
            owner: &owner,
        })
        .unwrap();
        crate::traits::Keychain::set(&kc, KEYRING_SERVICE, ACCOUNT_PAIRING, &Secret::new(ours))
            .unwrap();
        let (_, cred) = read_pairing_owned(dir.path(), &kc)
            .unwrap()
            .expect("pairing.json must be read");
        let cred = cred.expect("entry tagged as ours must be accepted");
        assert_eq!(cred.worker, "wk-ours");
        assert_eq!(cred.enrolment, "en-ours");

        // 2. Untagged legacy entry with matching revision is accepted read-only and never tagged.
        let untagged = untagged_credential("rev-1");
        crate::traits::Keychain::set(
            &kc,
            KEYRING_SERVICE,
            ACCOUNT_PAIRING,
            &Secret::new(untagged.clone()),
        )
        .unwrap();
        let (_, cred_legacy) = read_pairing_owned(dir.path(), &kc).unwrap().unwrap();
        let cred_legacy = cred_legacy.expect("untagged matching entry must be accepted read-only");
        assert_eq!(cred_legacy.worker, "wk-x");
        assert_eq!(
            crate::traits::Keychain::get(&kc, KEYRING_SERVICE, ACCOUNT_PAIRING)
                .unwrap()
                .expose(),
            untagged,
            "read_pairing_owned must never tag or mutate an untagged entry"
        );

        // 3. Foreign-tagged entry (even with matching revision!) is ignored and falls through
        //    to the private fallback file.
        let foreign = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-foreign",
            enrolment: "en-foreign",
            owner: "other-client@/other/folder",
        })
        .unwrap();
        crate::traits::Keychain::set(&kc, KEYRING_SERVICE, ACCOUNT_PAIRING, &Secret::new(foreign))
            .unwrap();
        // With no fallback file, foreign-tagged entry must NOT be returned.
        let (_, cred_none) = read_pairing_owned(dir.path(), &kc).unwrap().unwrap();
        assert!(
            cred_none.is_none(),
            "foreign-tagged shared entry must not be accepted when fallback is absent"
        );
        // With a private fallback file holding our revision, it falls through to the fallback.
        let fb_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-fallback",
            enrolment: "en-fallback",
            owner: &owner,
        })
        .unwrap();
        std::fs::write(dir.path().join(FALLBACK_PAIRING), fb_cred).unwrap();
        let (_, cred_fb) = read_pairing_owned(dir.path(), &kc).unwrap().unwrap();
        let cred_fb =
            cred_fb.expect("must fall through to private fallback on foreign-tagged slot");
        assert_eq!(cred_fb.worker, "wk-fallback");
        assert_eq!(cred_fb.enrolment, "en-fallback");
    }

    #[test]
    fn r12b_leave_with_unreadable_owner_allows_untagged_legacy_on_both_live_and_interrupted_paths()
    {
        // 1. Live Leave path (app.rs:3020): unreadable owner + untagged legacy entry must succeed
        //    and leave the untagged entry untouched.
        let dir1 = tempfile::TempDir::new().unwrap();
        let mut cfg1 = seed_pairing(
            dir1.path(),
            "rev-go",
            "https://hub.example.test:8443",
            false,
        );
        let untagged = untagged_credential("rev-go");
        let kc1 = SharedSlots::with(ACCOUNT_PAIRING, &untagged);
        let cid1 = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir1.path());
        std::fs::create_dir_all(cid1.parent().unwrap()).unwrap();
        std::fs::write(&cid1, "not json").unwrap();
        assert!(pairing_owner_id(dir1.path()).is_empty());

        let rev1 = publish_pairing_locked_with(
            dir1.path(),
            &kc1,
            &Ok(None),
            false,
            &mut cfg1,
            "rev-go",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("live Leave with unreadable owner must allow an untagged legacy entry");
        assert_ne!(rev1, "rev-go");
        assert_eq!(
            kc1.entry(ACCOUNT_PAIRING).as_deref(),
            Some(untagged.as_str()),
            "untagged legacy entry must stay untouched"
        );

        // 2. Interrupted Leave path (app.rs:4101): unreadable owner + untagged legacy entry must
        //    complete and leave the untagged entry untouched.
        let dir2 = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir2.path(),
            "rev-go",
            "https://hub.example.test:8443",
            false,
        );
        let (mut cfg2, _) = load_config(dir2.path()).unwrap();
        cfg2.pairing_revision = "rev-next".to_owned();
        cfg2.upstream_url.clear();
        cfg2.mode = "lead".to_owned();
        write_config_atomic(dir2.path(), &cfg2).unwrap();
        let cid2 = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir2.path());
        std::fs::create_dir_all(cid2.parent().unwrap()).unwrap();
        std::fs::write(&cid2, "not json").unwrap();
        assert!(pairing_owner_id(dir2.path()).is_empty());
        let kc2 = SharedSlots::with(ACCOUNT_PAIRING, &untagged);

        let rec = complete_interrupted_publication_locked(dir2.path(), &kc2, &Ok(None), false)
            .expect("interrupted Leave with unreadable owner must allow an untagged legacy entry")
            .expect("interrupted Leave must return recovery record");
        assert_eq!(rec.revision, "rev-next");
        assert_eq!(
            kc2.entry(ACCOUNT_PAIRING).as_deref(),
            Some(untagged.as_str()),
            "untagged legacy entry must stay untouched on interrupted Leave"
        );
    }

    #[test]
    fn r12b_owned_retire_recovery_keeps_fallback_holding_newer_revision() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let records = vec![PendingOwnedRetire {
            account: ACCOUNT_PAIRING.to_owned(),
            fallback: FALLBACK_PAIRING.to_owned(),
            revision: "rev-old".to_owned(),
            owner: owner.clone(),
            check_legacy_notice: false,
        }];
        write_owned_retire_markers(dir.path(), &records).unwrap();

        // Private fallback already holds a NEWER revision; owned-retire recovery for rev-old
        // must NOT delete it (guards app.rs:3460 / mutant M4).
        let newer = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-newer",
            worker: "wk-newer",
            enrolment: "",
            owner: &owner,
        })
        .unwrap();
        let fb_path = dir.path().join(FALLBACK_PAIRING);
        std::fs::write(&fb_path, &newer).unwrap();

        let kc = SharedSlots::default();
        let guard = lock_account_keychain(&Ok(None)).unwrap();
        let remaining =
            recover_owned_retirement_with_lock(&guard, dir.path(), &kc, &records, &owner, &[]);
        assert!(remaining.is_empty());
        assert!(
            fb_path.exists(),
            "owned-retire recovery must leave alone a fallback holding a newer revision"
        );
        assert_eq!(std::fs::read_to_string(&fb_path).unwrap(), newer);
    }

    #[test]
    fn r13_key_only_replacement_journals_and_retries_old_slot_retirement() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        struct FlakyDeleteSlots {
            inner: SharedSlots,
            fail_delete: AtomicBool,
        }
        impl KeychainBackend for FlakyDeleteSlots {
            fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
                self.inner.get(service, account)
            }
            fn set(
                &self,
                service: &str,
                account: &str,
                secret: &Secret,
            ) -> Result<(), KeychainError> {
                self.inner.set(service, account, secret)
            }
            fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
                if self.fail_delete.load(Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable(
                        "transient keychain delete failure".to_owned(),
                    ));
                }
                self.inner.delete(service, account)
            }
            fn is_always_present(&self) -> bool {
                true
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let mut cfg = seed_pairing(dir.path(), "rev-key-1", "", false);
        let old_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-key-1",
            worker: "",
            enrolment: "old-enrolment-secret",
            owner: &owner,
        })
        .unwrap();
        let kc = FlakyDeleteSlots {
            inner: SharedSlots::with(ACCOUNT_PAIRING, &old_cred),
            fail_delete: AtomicBool::new(true),
        };

        // Unpaired key-only replacement publishes to the alternate slot while post-commit
        // delete of the old slot fails.
        let new_rev = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-key-1",
            "",
            "new-enrolment-secret",
            "",
            false,
            write_file_atomic,
        )
        .expect("key-only replacement must commit");
        assert_ne!(new_rev, "rev-key-1");
        assert!(
            kc.inner.entry(ACCOUNT_PAIRING).is_some(),
            "old slot is still present after failed post-commit delete"
        );
        let pending = read_owned_retire_markers(dir.path()).unwrap();
        assert_eq!(
            pending.len(),
            1,
            "non-Leave credential replacement must journal old-slot retirement"
        );
        assert_eq!(pending[0].revision, "rev-key-1");
        assert_eq!(pending[0].account, ACCOUNT_PAIRING);

        // Once the keychain recovers, matched-revision recovery deletes the old key and
        // clears the retirement ledger.
        kc.fail_delete.store(false, Ordering::SeqCst);
        let rec =
            complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(rec.is_none());
        assert!(
            kc.inner.entry(ACCOUNT_PAIRING).is_none(),
            "recovered retirement must delete the superseded enrolment key"
        );
        assert!(
            !dir.path().join(OWNED_RETIRE_FILE).exists(),
            "owned retirement ledger must clear once old slot is deleted"
        );
        let (_, active_cred) = read_pairing_owned_with_backend(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!(
            active_cred.expect("new credential").enrolment,
            "new-enrolment-secret"
        );
    }

    #[test]
    fn r13_failed_second_leave_preserves_prior_firewall_retirement_marker() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut cfg = seed_pairing(
            dir.path(),
            "rev-joined",
            "https://hub.example.test:8443",
            false,
        );
        let kc = SharedSlots::default();

        // 1. First Leave commits and writes the pending firewall retirement marker.
        let rev_leave1 = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            true,
            &mut cfg,
            "rev-joined",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("first Leave must commit");
        let fw1 = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("first Leave must persist firewall marker");
        assert_eq!(fw1.revision, rev_leave1);

        // 2. URL-only save carries the firewall retirement marker forward without a worker.
        let rev_url_only = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            true,
            &mut cfg,
            &rev_leave1,
            "https://hub.example.test:8443",
            "",
            "",
            false,
            write_file_atomic,
        )
        .expect("URL-only save must commit");
        let fw2 = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("URL-only save must carry firewall marker forward");
        assert_eq!(fw2.revision, rev_url_only);

        // 3. Second Leave fails during pairing.json write and rolls back config.json.
        let _err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            true,
            &mut cfg,
            &rev_url_only,
            "",
            "",
            "",
            true,
            |_p, _b| Err("injected pairing.json write failure".to_owned()),
        )
        .expect_err("second Leave must fail and roll back");

        // The prior firewall retirement obligation for `rev_url_only` must be preserved.
        let fw_after = read_firewall_retire_marker(dir.path())
            .unwrap()
            .expect("failed second Leave must restore prior firewall retirement marker");
        assert_eq!(fw_after.revision, rev_url_only);

        // Restart sees the unchanged URL-only revision and still schedules firewall removal.
        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), true)
            .unwrap()
            .expect("restart must still schedule pending firewall retirement");
        assert!(rec.retire_firewall);
        assert!(rec.firewall_only);
        assert_eq!(rec.revision, rev_url_only);
    }

    #[test]
    fn r13_clearing_enrolment_key_during_keychain_outage_keeps_retirement_retryable() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        struct ToggleOptionalKeychain {
            inner: SharedSlots,
            unavailable: AtomicBool,
        }
        impl KeychainBackend for ToggleOptionalKeychain {
            fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
                if self.unavailable.load(Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("secret service down".to_owned()));
                }
                self.inner.get(service, account)
            }
            fn set(
                &self,
                service: &str,
                account: &str,
                secret: &Secret,
            ) -> Result<(), KeychainError> {
                if self.unavailable.load(Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("secret service down".to_owned()));
                }
                self.inner.set(service, account, secret)
            }
            fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
                if self.unavailable.load(Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("secret service down".to_owned()));
                }
                self.inner.delete(service, account)
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let mut cfg = seed_pairing(dir.path(), "rev-1", "https://hub.example.test:8443", false);
        let old_cred = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-1",
            worker: "wk-keep",
            enrolment: "secret-enrol-key",
            owner: &owner,
        })
        .unwrap();
        let kc = ToggleOptionalKeychain {
            inner: SharedSlots::with(ACCOUNT_PAIRING, &old_cred),
            unavailable: AtomicBool::new(false),
        };

        // Plan observes the owned credential while the keychain is up.
        let plan = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .expect("plan must succeed");
        let (expected_rev, server_url, key, worker, left) = match plan {
            PairingPlan::Publish {
                expected_revision,
                server_url,
                key,
                worker,
                left,
            } => (expected_revision, server_url, key, worker, left),
            _ => panic!("expected Publish plan"),
        };
        assert_eq!(worker, "wk-keep");
        assert!(key.is_empty());
        assert!(!left);

        // Optional keychain drops out before publication commits.
        kc.unavailable.store(true, Ordering::SeqCst);
        let new_rev = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            &expected_rev,
            &server_url,
            &key,
            &worker,
            left,
            write_file_atomic,
        )
        .expect("clearing enrolment key during optional keychain outage must commit to fallback");
        assert_ne!(new_rev, "rev-1");

        // The old slot's retirement must be durably recorded despite the outage.
        let pending = read_owned_retire_markers(dir.path()).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].revision, "rev-1");
        assert_eq!(pending[0].account, ACCOUNT_PAIRING);

        // Once the keychain recovers, recovery deletes the old enrolment key while the new
        // revision keeps the worker.
        kc.unavailable.store(false, Ordering::SeqCst);
        let _ = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false).unwrap();
        assert!(
            kc.inner.entry(ACCOUNT_PAIRING).is_none(),
            "old enrolment key must be retired once keychain recovers"
        );
        assert!(!dir.path().join(OWNED_RETIRE_FILE).exists());
        let (_, cred) = read_pairing_owned_with_backend(dir.path(), &kc)
            .unwrap()
            .unwrap();
        let cred = cred.expect("preserved worker in fallback");
        assert_eq!(cred.worker, "wk-keep");
        assert!(cred.enrolment.is_empty());
    }

    #[test]
    fn r13_blank_shared_slot_is_absent_for_firewall_recovery() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir.path(),
            "rev-url",
            "https://hub.example.test:8443",
            false,
        );
        write_firewall_retire_marker(dir.path(), "rev-url", SERVER_COMMANDS_FIREWALL_RULE_ID)
            .unwrap();

        // Whitespace-only shared slot must be classified as Absent, not Unknown.
        let blank_kc = SharedSlots::with(ACCOUNT_PAIRING, "   \n\t ");
        assert_eq!(
            slot_worker_presence(&blank_kc, dir.path(), false, "rev-url"),
            WorkerPresence::Absent
        );
        let rec = complete_interrupted_publication_locked(dir.path(), &blank_kc, &Ok(None), true)
            .unwrap()
            .expect("blank shared slot must allow firewall retirement recovery");
        assert!(rec.retire_firewall);
        assert!(rec.firewall_only);
        assert_eq!(rec.revision, "rev-url");

        // Nonblank malformed JSON must still be classified as Unknown and defer retirement.
        let corrupt_kc = SharedSlots::with(ACCOUNT_PAIRING, "{not-json");
        assert_eq!(
            slot_worker_presence(&corrupt_kc, dir.path(), false, "rev-url"),
            WorkerPresence::Unknown
        );
        let deferred =
            complete_interrupted_publication_locked(dir.path(), &corrupt_kc, &Ok(None), true)
                .unwrap();
        assert!(
            deferred.is_none(),
            "nonblank malformed JSON must remain Unknown and defer firewall retirement"
        );
    }

    #[test]
    fn r13_same_revision_fallback_publish_takes_precedence_over_untagged_legacy() {
        let dir = tempfile::TempDir::new().unwrap();
        seed_pairing(
            dir.path(),
            "rev-legacy-same",
            "https://hub.example.test:8443",
            false,
        );
        let untagged = r#"{"revision":"rev-legacy-same","worker":"old-legacy-wk","enrolment":""}"#;
        let kc = crate::traits::FakeKeychain::default();
        kc.set(
            KEYRING_SERVICE,
            ACCOUNT_PAIRING,
            &Secret::new(untagged.to_owned()),
        )
        .unwrap();

        // Publish a replacement for the SAME revision while the shared slot holds an
        // untagged legacy entry.
        publish_pairing_credential(
            dir.path(),
            &kc,
            false,
            "rev-legacy-same",
            "new-fallback-wk",
            "new-enrol",
        )
        .expect("same-revision publish into untagged slot routes to private fallback");

        // Untagged shared entry remains byte-identical.
        assert_eq!(
            kc.get(KEYRING_SERVICE, ACCOUNT_PAIRING).unwrap().expose(),
            untagged
        );

        // read_pairing_owned returns the replacement from the private fallback, not the
        // hidden old untagged entry.
        let (_, cred) = read_pairing_owned(dir.path(), &kc).unwrap().unwrap();
        let cred = cred.expect("replacement credential must be visible");
        assert_eq!(cred.worker, "new-fallback-wk");
        assert_eq!(cred.enrolment, "new-enrol");

        // Without the private fallback, read_pairing_owned still reads the untagged legacy
        // entry read-only.
        std::fs::remove_file(dir.path().join(FALLBACK_PAIRING)).unwrap();
        let (_, legacy_cred) = read_pairing_owned(dir.path(), &kc).unwrap().unwrap();
        assert_eq!(legacy_cred.expect("legacy cred").worker, "old-legacy-wk");
    }

    #[test]
    fn r13_malformed_owner_field_is_rejected_not_treated_as_untagged_legacy() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        struct RecoverOnSecondRead {
            calls: std::sync::atomic::AtomicUsize,
            payload: String,
        }
        impl KeychainBackend for RecoverOnSecondRead {
            fn get(&self, _service: &str, _account: &str) -> Result<Secret, KeychainError> {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(KeychainError::Unavailable(
                        "first read unavailable".to_owned(),
                    ))
                } else {
                    Ok(Secret::new(self.payload.clone()))
                }
            }
            fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
                Ok(())
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
                Ok(())
            }
            fn is_always_present(&self) -> bool {
                false
            }
        }

        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(
            dir.path(),
            "rev-malformed-owner",
            "https://hub.example.test:8443",
            false,
        );
        let malformed = r#"{"revision":"rev-malformed-owner","worker":"wk-bad","enrolment":"en-1","owner":null}"#;
        let kc = SharedSlots::with(ACCOUNT_PAIRING, malformed);

        // 1. read_pairing_owned must reject `"owner": null` when no fallback exists.
        let err = read_pairing_owned_with_backend(dir.path(), &kc)
            .expect_err("malformed owner must not be treated as untagged legacy");
        assert!(
            err.contains("invalid pairing credential JSON"),
            "unexpected: {err}"
        );

        // 2. Worker-preserving key clear must fail closed on `"owner": null`.
        let plan_err = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .err()
            .expect("worker-preserving save must refuse malformed owner");
        assert!(
            plan_err.contains("invalid pairing credential JSON"),
            "unexpected: {plan_err}"
        );

        // 3. Planner follow-up read (when optional keychain recovers on second read) must
        //    also reject `"owner": null`.
        let second_read_kc = RecoverOnSecondRead {
            calls: std::sync::atomic::AtomicUsize::new(0),
            payload: malformed.to_owned(),
        };
        let plan_err2 =
            plan_settings_pairing("en", dir.path(), &second_read_kc, &cfg, "", false, "", true)
                .err()
                .expect("planner follow-up read must also reject malformed owner");
        assert!(
            plan_err2.contains("invalid pairing credential JSON"),
            "unexpected: {plan_err2}"
        );

        // 4. With a valid matching private fallback, read_pairing_owned returns the fallback.
        let fb = r#"{"revision":"rev-malformed-owner","worker":"wk-fb","enrolment":""}"#;
        std::fs::write(dir.path().join(FALLBACK_PAIRING), fb).unwrap();
        let (_, cred) = read_pairing_owned_with_backend(dir.path(), &kc)
            .expect("valid matching fallback must succeed despite malformed shared owner")
            .unwrap();
        assert_eq!(cred.expect("fallback cred").worker, "wk-fb");
    }

    #[test]
    fn r13_unparseable_recovery_markers_return_error_and_keep_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let corrupt = "{not valid json";

        let owned_path = dir.path().join(OWNED_RETIRE_FILE);
        std::fs::write(&owned_path, corrupt).unwrap();
        let err = read_owned_retire_markers(dir.path())
            .err()
            .expect("corrupt owned-retire ledger must return Err");
        assert!(err.contains(OWNED_RETIRE_FILE), "unexpected: {err}");
        assert!(
            owned_path.exists(),
            "corrupt owned-retire ledger must be kept"
        );
        assert_eq!(std::fs::read_to_string(&owned_path).unwrap(), corrupt);

        let staged_path = dir.path().join(STAGED_PAIRING_FILE);
        std::fs::write(&staged_path, corrupt).unwrap();
        let err = read_staged_marker(dir.path())
            .err()
            .expect("corrupt staged marker must return Err");
        assert!(err.contains(STAGED_PAIRING_FILE), "unexpected: {err}");
        assert!(staged_path.exists(), "corrupt staged marker must be kept");
        assert_eq!(std::fs::read_to_string(&staged_path).unwrap(), corrupt);

        let fw_path = dir.path().join(FIREWALL_RETIRE_FILE);
        std::fs::write(&fw_path, corrupt).unwrap();
        let err = read_firewall_retire_marker(dir.path())
            .err()
            .expect("corrupt firewall marker must return Err");
        assert!(err.contains(FIREWALL_RETIRE_FILE), "unexpected: {err}");
        assert!(fw_path.exists(), "corrupt firewall marker must be kept");
        assert_eq!(std::fs::read_to_string(&fw_path).unwrap(), corrupt);
    }

    #[test]
    fn r13_read_pairing_owned_does_not_initialize_client_identity() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = seed_pairing(
            dir.path(),
            "rev-fresh",
            "https://hub.example.test:8443",
            false,
        );
        let cid_path = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path());
        let cid_lock = dir.path().join("data").join(".client_id.lock");
        assert!(!cid_path.exists());
        assert!(!cid_lock.exists());

        let untagged = r#"{"revision":"rev-fresh","worker":"wk-1","enrolment":""}"#;
        let kc = crate::traits::FakeKeychain::default();
        kc.set(
            KEYRING_SERVICE,
            ACCOUNT_PAIRING,
            &Secret::new(untagged.to_owned()),
        )
        .unwrap();
        let (_, cred) = read_pairing_owned(dir.path(), &kc).unwrap().unwrap();
        assert_eq!(cred.expect("untagged cred").worker, "wk-1");
        assert!(
            !cid_path.exists(),
            "read_pairing_owned must not create data/.client_id"
        );
        assert!(
            !cid_lock.exists(),
            "read_pairing_owned must not create data/.client_id.lock"
        );

        // Also verify planner follow-up read (when no credential is returned on first read)
        // does not initialize data/.client_id.
        let empty_kc = SharedSlots::default();
        let _ =
            plan_settings_pairing("en", dir.path(), &empty_kc, &cfg, "", false, "", true).unwrap();
        assert!(
            !cid_path.exists(),
            "plan_settings_pairing must not create data/.client_id"
        );
        assert!(
            !cid_lock.exists(),
            "plan_settings_pairing must not create data/.client_id.lock"
        );
    }

    #[test]
    fn r13_leave_during_keychain_outage_retries_untagged_legacy_notice_on_recovery() {
        use cashpilot_desktop_runtime::keychain::KeychainBackend;
        struct OutageKeychain {
            inner: SharedSlots,
            down: AtomicBool,
        }
        impl KeychainBackend for OutageKeychain {
            fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
                if self.down.load(Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("keychain locked".to_owned()));
                }
                self.inner.get(service, account)
            }
            fn set(
                &self,
                service: &str,
                account: &str,
                secret: &Secret,
            ) -> Result<(), KeychainError> {
                if self.down.load(Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("keychain locked".to_owned()));
                }
                self.inner.set(service, account, secret)
            }
            fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
                if self.down.load(Ordering::SeqCst) {
                    return Err(KeychainError::Unavailable("keychain locked".to_owned()));
                }
                self.inner.delete(service, account)
            }
            fn is_always_present(&self) -> bool {
                true
            }
        }

        // Part A: Live Leave during keychain outage.
        let dir = tempfile::TempDir::new().unwrap();
        let _owner = pairing_owner_id(dir.path());
        let mut cfg = seed_pairing(dir.path(), "rev-go", "https://hub.example.test:8443", false);
        let untagged = r#"{"revision":"rev-go","worker":"wk-go","enrolment":""}"#;
        let kc = OutageKeychain {
            inner: SharedSlots::with(ACCOUNT_PAIRING, untagged),
            down: AtomicBool::new(true),
        };

        let (_new_rev, immediate_notice) = publish_pairing_locked_with_report(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-go",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("live Leave during keychain outage must commit");
        assert!(
            immediate_notice.is_none(),
            "notice cannot be emitted while keychain is unreadable"
        );
        let pending = read_owned_retire_markers(dir.path()).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].check_legacy_notice);

        // Keychain recovers: matched-revision recovery surfaces the manual-removal notice
        // without adopting or deleting the untagged entry.
        kc.down.store(false, Ordering::SeqCst);
        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .unwrap()
            .expect("matched-revision recovery must surface deferred legacy notice");
        assert!(rec.firewall_only);
        assert!(!rec.retire_firewall);
        assert!(
            rec.legacy_notice
                .as_deref()
                .is_some_and(|n| n.contains(ACCOUNT_PAIRING)),
            "expected untagged legacy notice naming {ACCOUNT_PAIRING}, got {:?}",
            rec.legacy_notice
        );
        assert_eq!(
            kc.inner.entry(ACCOUNT_PAIRING).as_deref(),
            Some(untagged),
            "untagged legacy entry must stay byte-identical"
        );
        assert!(!dir.path().join(OWNED_RETIRE_FILE).exists());
        assert!(
            complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
                .unwrap()
                .is_none(),
            "deferred legacy notice must not re-emit on a subsequent startup"
        );

        // Part B: Interrupted Leave during keychain outage.
        let dir2 = tempfile::TempDir::new().unwrap();
        let _owner2 = pairing_owner_id(dir2.path());
        seed_pairing(
            dir2.path(),
            "rev-go-2",
            "https://hub.example.test:8443",
            false,
        );
        let (mut cfg2, _) = load_config(dir2.path()).unwrap();
        cfg2.pairing_revision = "rev-leave-2".to_owned();
        cfg2.upstream_url.clear();
        cfg2.mode = "lead".to_owned();
        write_config_atomic(dir2.path(), &cfg2).unwrap();
        let untagged2 = r#"{"revision":"rev-go-2","worker":"wk-go-2","enrolment":""}"#;
        let kc2 = OutageKeychain {
            inner: SharedSlots::with(ACCOUNT_PAIRING, untagged2),
            down: AtomicBool::new(true),
        };

        let rec_int = complete_interrupted_publication_locked(dir2.path(), &kc2, &Ok(None), false)
            .unwrap()
            .expect("interrupted Leave must complete");
        assert!(rec_int.left);
        assert!(rec_int.legacy_notice.is_none());

        kc2.down.store(false, Ordering::SeqCst);
        let rec_after =
            complete_interrupted_publication_locked(dir2.path(), &kc2, &Ok(None), false)
                .unwrap()
                .expect("recovery after interrupted Leave must surface deferred legacy notice");
        assert!(rec_after.firewall_only);
        assert!(!rec_after.retire_firewall);
        assert!(
            rec_after
                .legacy_notice
                .as_deref()
                .is_some_and(|n| n.contains(ACCOUNT_PAIRING))
        );
        assert_eq!(kc2.inner.entry(ACCOUNT_PAIRING).as_deref(), Some(untagged2));
    }

    #[test]
    fn r13_read_pairing_owned_checks_fallback_owner_and_prefers_post_join_worker() {
        let dir = tempfile::TempDir::new().unwrap();
        let other_dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let foreign_owner = pairing_owner_id(other_dir.path());
        seed_pairing(
            dir.path(),
            "rev-parity",
            "https://hub.example.test:8443",
            false,
        );

        let fb_path = dir.path().join(FALLBACK_PAIRING);

        // (a) Foreign-tagged fallback must be ignored even when shared slot is absent or foreign.
        let foreign_fb = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-parity",
            worker: "wk-foreign",
            enrolment: "",
            owner: &foreign_owner,
        })
        .unwrap();
        std::fs::write(&fb_path, &foreign_fb).unwrap();
        let empty_kc = crate::traits::FakeKeychain::default();
        let (_, cred) = read_pairing_owned(dir.path(), &empty_kc).unwrap().unwrap();
        assert!(
            cred.is_none(),
            "foreign-tagged fallback file must be ignored by read_pairing_owned"
        );

        // (a2) Malformed owner in fallback file must return Err.
        std::fs::write(
            &fb_path,
            r#"{"revision":"rev-parity","worker":"wk-bad","enrolment":"","owner":null}"#,
        )
        .unwrap();
        let err = read_pairing_owned(dir.path(), &empty_kc)
            .expect_err("malformed owner in fallback file must be rejected");
        assert!(
            err.contains("invalid pairing credential JSON"),
            "unexpected: {err}"
        );

        // (b1) Same-revision untagged shared entry without worker key next to an owned
        //      fallback with a post-join worker key -> returns the worker key.
        let owned_fb = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-parity",
            worker: "wk-post-join",
            enrolment: "",
            owner: &owner,
        })
        .unwrap();
        std::fs::write(&fb_path, &owned_fb).unwrap();
        let untagged_no_worker =
            r#"{"revision":"rev-parity","worker":"","enrolment":"enrol-only"}"#;
        let kc_untagged = crate::traits::FakeKeychain::default();
        kc_untagged
            .set(
                KEYRING_SERVICE,
                ACCOUNT_PAIRING,
                &Secret::new(untagged_no_worker.to_owned()),
            )
            .unwrap();
        let (_, cred) = read_pairing_owned(dir.path(), &kc_untagged)
            .unwrap()
            .unwrap();
        assert_eq!(
            cred.expect("post-join worker must win over untagged shared without worker")
                .worker,
            "wk-post-join"
        );

        // (b2) Same-revision OURS shared entry without worker key next to an owned
        //      fallback with a post-join worker key -> returns the worker key.
        let ours_no_worker = serde_json::to_string(&OwnedPairingCredential {
            revision: "rev-parity",
            worker: "",
            enrolment: "enrol-only",
            owner: &owner,
        })
        .unwrap();
        let kc_ours = crate::traits::FakeKeychain::default();
        kc_ours
            .set(
                KEYRING_SERVICE,
                ACCOUNT_PAIRING,
                &Secret::new(ours_no_worker),
            )
            .unwrap();
        let (_, cred) = read_pairing_owned(dir.path(), &kc_ours).unwrap().unwrap();
        assert_eq!(
            cred.expect("post-join worker must win over ours shared without worker")
                .worker,
            "wk-post-join"
        );

        // (b3) Same-revision OURS shared entry without worker key next to a FOREIGN-tagged
        //      fallback -> ignores foreign fallback and returns ours shared entry.
        std::fs::write(&fb_path, &foreign_fb).unwrap();
        let (_, cred) = read_pairing_owned(dir.path(), &kc_ours).unwrap().unwrap();
        let cred = cred.expect("ours shared entry must be returned");
        assert!(cred.worker.is_empty());
        assert_eq!(cred.enrolment, "enrol-only");
    }

    // ---- r14: #1452 CodeRabbit review 6410388872 ---------------------------------

    fn r14_tagged_credential(revision: &str, worker: &str, enrolment: &str, owner: &str) -> String {
        serde_json::to_string(&OwnedPairingCredential {
            revision,
            worker,
            enrolment,
            owner,
        })
        .unwrap()
    }

    /// Make this folder's owner ID unreadable; returns what `.client_id` held.
    fn r14_break_client_id(dir: &Path) -> Vec<u8> {
        let cid = cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir);
        let original = std::fs::read(&cid).unwrap();
        std::fs::write(&cid, "not json").unwrap();
        assert!(existing_pairing_owner_id(dir).is_empty());
        original
    }

    /// A tagged fallback whose owner cannot be checked is unknown ownership, not "no
    /// credential": a key clear must not publish a revision without its worker.
    #[test]
    fn r14_key_clear_refuses_when_tagged_fallback_owner_is_unreadable() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        assert!(!owner.is_empty());
        let url = "https://hub.example.test:8443";
        let cfg = seed_pairing(dir.path(), "rev-1", url, false);
        // A save during a Secret Service outage put the worker in the tagged fallback;
        // the shared entry is now confirmed missing.
        std::fs::write(
            dir.path().join(FALLBACK_PAIRING),
            r14_tagged_credential("rev-1", "wk-keep", "en-1", &owner),
        )
        .unwrap();
        let kc = SharedSlots::default();
        let original = r14_break_client_id(dir.path());

        let err = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .err()
            .expect("a key clear must be refused while the fallback's owner cannot be checked");
        assert!(
            err.contains("owner ID is unreadable"),
            "unexpected error: {err}"
        );

        // Explicit Leave stays independent of this read.
        let leave = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", true, "", false)
            .expect("Leave must not depend on the fallback owner read");
        assert!(matches!(leave, PairingPlan::Publish { left: true, .. }));

        // A fallback confirmed foreign is still ignored, never used.
        std::fs::write(
            cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path()),
            &original,
        )
        .unwrap();
        let foreign = "other-client-id@/some/other/folder";
        std::fs::write(
            dir.path().join(FALLBACK_PAIRING),
            r14_tagged_credential("rev-1", "wk-foreign", "en-f", foreign),
        )
        .unwrap();
        let (_, cred) = read_pairing_owned_with_backend(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert!(cred.is_none(), "a foreign-tagged fallback must be ignored");

        // With the owner restored, the worker is still there and carried forward.
        std::fs::write(
            dir.path().join(FALLBACK_PAIRING),
            r14_tagged_credential("rev-1", "wk-keep", "en-1", &owner),
        )
        .unwrap();
        match plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true).unwrap() {
            PairingPlan::Publish { worker, key, .. } => {
                assert_eq!(worker, "wk-keep");
                assert!(key.is_empty());
            }
            _ => panic!("expected a key-clear publication"),
        }
    }

    /// An unreadable optional fallback leaves a readable shared credential readable for
    /// read-only callers; a save that carries the worker forward still refuses.
    #[test]
    fn r14_unreadable_fallback_does_not_hide_a_readable_shared_credential() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let url = "https://hub.example.test:8443";
        let cfg = seed_pairing(dir.path(), "rev-1", url, false);
        std::fs::write(dir.path().join(FALLBACK_PAIRING), "{not-valid-json").unwrap();

        // 1. Matching untagged shared entry.
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &untagged_credential("rev-1"));
        let (_, cred) = read_pairing_owned_with_backend(dir.path(), &kc)
            .expect("an unreadable optional fallback must not fail the read")
            .unwrap();
        assert_eq!(cred.expect("shared credential").enrolment, "en-x");
        let err = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .err()
            .expect("a worker-preserving save must refuse when the override is unreadable");
        assert!(
            err.contains("invalid pairing credential JSON"),
            "unexpected error: {err}"
        );

        // 2. Owned enrolment-only shared entry (the worker probe reads the fallback).
        let kc_ours = SharedSlots::with(
            ACCOUNT_PAIRING,
            &r14_tagged_credential("rev-1", "", "en-only", &owner),
        );
        let (_, cred) = read_pairing_owned_with_backend(dir.path(), &kc_ours)
            .expect("an unreadable optional fallback must not fail the read")
            .unwrap();
        assert_eq!(cred.expect("owned shared credential").enrolment, "en-only");
        assert!(
            plan_settings_pairing("en", dir.path(), &kc_ours, &cfg, "", false, "", true).is_err(),
            "a worker-preserving save must refuse when the override is unreadable"
        );

        // A valid matching override is still preferred.
        std::fs::write(
            dir.path().join(FALLBACK_PAIRING),
            r14_tagged_credential("rev-1", "wk-fb", "en-fb", &owner),
        )
        .unwrap();
        let (_, cred) = read_pairing_owned_with_backend(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!(cred.unwrap().worker, "wk-fb");
    }

    /// Worker detection uses the reader's ownership and precedence rules.
    #[test]
    fn r14_worker_presence_follows_reader_precedence() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let url = "https://hub.example.test:8443";
        seed_pairing(dir.path(), "rev-1", url, false);
        let fb_path = dir.path().join(FALLBACK_PAIRING);

        // This folder's same-revision fallback has no worker and overrides the untagged
        // shared entry that has one.
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &untagged_credential("rev-1"));
        std::fs::write(&fb_path, r14_tagged_credential("rev-1", "", "en-1", &owner)).unwrap();
        assert_eq!(
            slot_worker_presence(&kc, dir.path(), false, "rev-1"),
            WorkerPresence::Absent
        );
        // So recovery schedules the pending firewall removal instead of clearing it.
        write_firewall_retire_marker(dir.path(), "rev-1", SERVER_COMMANDS_FIREWALL_RULE_ID)
            .unwrap();
        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), true)
            .unwrap()
            .expect("a pending firewall retirement must be delivered");
        assert!(rec.retire_firewall);
        assert!(dir.path().join(FIREWALL_RETIRE_FILE).exists());

        // An unreadable override beside a shared worker leaves presence unknown.
        std::fs::write(&fb_path, "{not-valid-json").unwrap();
        assert_eq!(
            slot_worker_presence(&kc, dir.path(), false, "rev-1"),
            WorkerPresence::Unknown
        );
        std::fs::remove_file(&fb_path).unwrap();
        assert_eq!(
            slot_worker_presence(&kc, dir.path(), false, "rev-1"),
            WorkerPresence::Confirmed
        );

        // Another folder's worker is not this folder's.
        let foreign = SharedSlots::with(
            ACCOUNT_PAIRING,
            &r14_tagged_credential(
                "rev-1",
                "wk-f",
                "en-f",
                "other-client-id@/some/other/folder",
            ),
        );
        assert_eq!(
            slot_worker_presence(&foreign, dir.path(), false, "rev-1"),
            WorkerPresence::Absent
        );

        // A tagged entry whose owner cannot be checked stays unknown.
        let ours = SharedSlots::with(
            ACCOUNT_PAIRING,
            &r14_tagged_credential("rev-1", "wk-o", "en-o", &owner),
        );
        assert_eq!(
            slot_worker_presence(&ours, dir.path(), false, "rev-1"),
            WorkerPresence::Confirmed
        );
        r14_break_client_id(dir.path());
        assert_eq!(
            slot_worker_presence(&ours, dir.path(), false, "rev-1"),
            WorkerPresence::Unknown
        );
    }

    /// Matched-revision recovery reads the firewall marker before the cleanup that
    /// consumes a deferred legacy notice, so a broken marker does not lose the notice.
    #[test]
    fn r14_unreadable_firewall_marker_keeps_the_deferred_legacy_notice() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        seed_pairing(dir.path(), "rev-new", "", true);
        let untagged = r#"{"revision":"rev-go","worker":"wk-go","enrolment":""}"#;
        let kc = SharedSlots::with(ACCOUNT_PAIRING, untagged);
        write_owned_retire_markers(
            dir.path(),
            &[PendingOwnedRetire {
                account: ACCOUNT_PAIRING.to_owned(),
                fallback: FALLBACK_PAIRING.to_owned(),
                revision: "rev-go".to_owned(),
                owner,
                check_legacy_notice: true,
            }],
        )
        .unwrap();
        let fw = dir.path().join(FIREWALL_RETIRE_FILE);
        std::fs::write(&fw, "{broken").unwrap();

        let err = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .err()
            .expect("an unparsable firewall marker must fail recovery");
        assert!(
            err.contains(FIREWALL_RETIRE_FILE),
            "unexpected error: {err}"
        );
        assert!(
            dir.path().join(OWNED_RETIRE_FILE).exists(),
            "the deferred notice record must not be consumed"
        );

        // After the user repairs the marker, the notice reaches the renderer.
        std::fs::remove_file(&fw).unwrap();
        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .unwrap()
            .expect("recovery must deliver the deferred notice");
        assert!(
            rec.legacy_notice
                .as_deref()
                .is_some_and(|n| n.contains(ACCOUNT_PAIRING)),
            "expected the legacy notice, got {:?}",
            rec.legacy_notice
        );
        assert_eq!(kc.entry(ACCOUNT_PAIRING).as_deref(), Some(untagged));
    }

    /// The first read of the keychain fails, every later read succeeds.
    struct FirstGetFails {
        inner: SharedSlots,
        failed: AtomicBool,
    }

    impl cashpilot_desktop_runtime::keychain::KeychainBackend for FirstGetFails {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            if !self.failed.swap(true, Ordering::SeqCst) {
                return Err(KeychainError::LockedOrDenied("transient".to_owned()));
            }
            self.inner.get(service, account)
        }
        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            self.inner.set(service, account, value)
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            self.inner.delete(service, account)
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    /// With an unreadable owner ID, a Leave whose first legacy check failed reports the
    /// untagged entry that its ownership read then confirmed, in both Leave paths.
    #[test]
    fn r14_leave_reports_the_legacy_entry_its_second_read_confirmed() {
        let untagged = r#"{"revision":"rev-go","worker":"wk-go","enrolment":""}"#;

        // Live Leave.
        let dir = tempfile::TempDir::new().unwrap();
        pairing_owner_id(dir.path());
        let mut cfg = seed_pairing(dir.path(), "rev-go", "https://hub.example.test:8443", false);
        r14_break_client_id(dir.path());
        let kc = FirstGetFails {
            inner: SharedSlots::with(ACCOUNT_PAIRING, untagged),
            failed: AtomicBool::new(false),
        };
        let (_, notice) = publish_pairing_locked_with_report(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-go",
            "",
            "",
            "",
            true,
            write_file_atomic,
        )
        .expect("Leave beside a confirmed untagged entry must commit");
        assert!(
            notice
                .as_deref()
                .is_some_and(|n| n.contains(ACCOUNT_PAIRING)),
            "expected the legacy notice, got {notice:?}"
        );
        assert_eq!(kc.inner.entry(ACCOUNT_PAIRING).as_deref(), Some(untagged));

        // Interrupted Leave.
        let dir2 = tempfile::TempDir::new().unwrap();
        pairing_owner_id(dir2.path());
        seed_pairing(
            dir2.path(),
            "rev-go",
            "https://hub.example.test:8443",
            false,
        );
        let (mut cfg2, _) = load_config(dir2.path()).unwrap();
        cfg2.pairing_revision = "rev-leave".to_owned();
        cfg2.upstream_url.clear();
        cfg2.mode = "lead".to_owned();
        write_config_atomic(dir2.path(), &cfg2).unwrap();
        r14_break_client_id(dir2.path());
        let kc2 = FirstGetFails {
            inner: SharedSlots::with(ACCOUNT_PAIRING, untagged),
            failed: AtomicBool::new(false),
        };
        let rec = complete_interrupted_publication_locked(dir2.path(), &kc2, &Ok(None), false)
            .unwrap()
            .expect("interrupted Leave must complete");
        assert!(rec.left);
        assert!(
            rec.legacy_notice
                .as_deref()
                .is_some_and(|n| n.contains(ACCOUNT_PAIRING)),
            "expected the legacy notice, got {:?}",
            rec.legacy_notice
        );
        assert_eq!(kc2.inner.entry(ACCOUNT_PAIRING).as_deref(), Some(untagged));
    }

    /// Shared slots whose writes and deletes can be made to fail.
    struct FailingWrites {
        inner: SharedSlots,
        fail_set: AtomicBool,
        fail_delete: AtomicBool,
    }

    impl cashpilot_desktop_runtime::keychain::KeychainBackend for FailingWrites {
        fn get(&self, service: &str, account: &str) -> Result<Secret, KeychainError> {
            self.inner.get(service, account)
        }
        fn set(&self, service: &str, account: &str, value: &Secret) -> Result<(), KeychainError> {
            if self.fail_set.load(Ordering::SeqCst) {
                return Err(KeychainError::Unavailable(
                    "injected set failure".to_owned(),
                ));
            }
            self.inner.set(service, account, value)
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            if self.fail_delete.load(Ordering::SeqCst) {
                return Err(KeychainError::Unavailable(
                    "injected delete failure".to_owned(),
                ));
            }
            self.inner.delete(service, account)
        }
        fn is_always_present(&self) -> bool {
            true
        }
    }

    /// A publication never overwrites the staging record of an earlier, uncommitted
    /// entry in the slot it stages into; cleanup of that entry runs first.
    #[test]
    fn r14_publication_keeps_an_earlier_staged_record_for_the_same_slot() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let url = "https://hub.example.test:8443";
        // The next publication stages into ACCOUNT_PAIRING (alternate flips to false).
        let mut cfg = seed_pairing(dir.path(), "rev-1", url, true);
        let earlier = r14_tagged_credential("rev-x", "", "en-x", &owner);
        write_staged_marker(dir.path(), ACCOUNT_PAIRING, "rev-x", &owner).unwrap();
        let kc = FailingWrites {
            inner: SharedSlots::with(ACCOUNT_PAIRING, &earlier),
            fail_set: AtomicBool::new(true),
            fail_delete: AtomicBool::new(true),
        };

        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            url,
            "en-new",
            "",
            false,
            write_file_atomic,
        )
        .expect_err("the publication must fail");
        let marker = read_staged_marker(dir.path())
            .unwrap()
            .expect("the earlier staging record must be kept");
        assert_eq!(marker.revision, "rev-x");
        assert!(err.contains("rev-x"), "unexpected error: {err}");
        assert_eq!(marker.account, ACCOUNT_PAIRING);
        assert_eq!(
            kc.inner.entry(ACCOUNT_PAIRING).as_deref(),
            Some(earlier.as_str())
        );
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-1"
        );

        // Once cleanup can delete the earlier entry, the publication proceeds.
        kc.fail_set.store(false, Ordering::SeqCst);
        kc.fail_delete.store(false, Ordering::SeqCst);
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        let rev = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            url,
            "en-new",
            "",
            false,
            write_file_atomic,
        )
        .expect("the publication must succeed after cleanup");
        assert!(read_staged_marker(dir.path()).unwrap().is_none());
        let (stored, _) =
            parse_stored_pairing_credential(&kc.inner.entry(ACCOUNT_PAIRING).unwrap()).unwrap();
        assert_eq!(stored.revision, rev);
        assert_eq!(stored.enrolment, "en-new");
    }

    /// A blank recovery record is a parse error that keeps the file, never absence.
    #[test]
    fn r14_blank_recovery_records_are_rejected_not_treated_as_absent() {
        for blank in ["", "  \n"] {
            let dir = tempfile::TempDir::new().unwrap();
            for name in [OWNED_RETIRE_FILE, STAGED_PAIRING_FILE, FIREWALL_RETIRE_FILE] {
                std::fs::write(dir.path().join(name), blank).unwrap();
            }
            let err = read_owned_retire_markers(dir.path())
                .err()
                .expect("blank ledger");
            assert!(err.contains(OWNED_RETIRE_FILE), "unexpected error: {err}");
            let err = read_staged_marker(dir.path())
                .err()
                .expect("blank staged marker");
            assert!(err.contains(STAGED_PAIRING_FILE), "unexpected error: {err}");
            let err = read_firewall_retire_marker(dir.path())
                .err()
                .expect("blank firewall marker");
            assert!(
                err.contains(FIREWALL_RETIRE_FILE),
                "unexpected error: {err}"
            );

            // A later publication must not replace the blank ledger.
            let url = "https://hub.example.test:8443";
            let mut cfg = seed_pairing(dir.path(), "rev-1", url, false);
            pairing_owner_id(dir.path());
            let kc = SharedSlots::default();
            assert!(
                publish_pairing_locked_with(
                    dir.path(),
                    &kc,
                    &Ok(None),
                    false,
                    &mut cfg,
                    "rev-1",
                    url,
                    "en-new",
                    "",
                    false,
                    write_file_atomic,
                )
                .is_err()
            );
            for name in [OWNED_RETIRE_FILE, STAGED_PAIRING_FILE, FIREWALL_RETIRE_FILE] {
                assert_eq!(
                    std::fs::read_to_string(dir.path().join(name)).unwrap(),
                    blank
                );
            }
            assert_eq!(
                read_pairing_file(dir.path()).unwrap().unwrap().revision,
                "rev-1"
            );
        }
    }

    // ---- r15: #1452 CodeRabbit review 6412176100 ---------------------------------

    /// A matching shared entry tagged while this folder's owner ID is unreadable may be
    /// ours: a key clear must not publish a revision without the worker it may hold.
    #[test]
    fn r15_key_clear_refuses_when_tagged_shared_worker_owner_is_unreadable() {
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        assert!(!owner.is_empty());
        let url = "https://hub.example.test:8443";
        let cfg = seed_pairing(dir.path(), "rev-1", url, false);
        let kc = SharedSlots::with(
            ACCOUNT_PAIRING,
            &r14_tagged_credential("rev-1", "wk-keep", "", &owner),
        );
        let original = r14_break_client_id(dir.path());

        let err = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true)
            .err()
            .expect("a key clear must be refused while the shared entry's owner is unknown");
        assert!(
            err.contains("owner ID is unreadable"),
            "unexpected error: {err}"
        );

        // Explicit Leave stays independent of the worker read.
        let leave = plan_settings_pairing("en", dir.path(), &kc, &cfg, "", true, "", false)
            .expect("Leave must not depend on the shared entry's owner");
        assert!(matches!(leave, PairingPlan::Publish { left: true, .. }));

        // A confirmed absent entry still plans a key clear with no worker.
        let empty = SharedSlots::default();
        match plan_settings_pairing("en", dir.path(), &empty, &cfg, "", false, "", true).unwrap() {
            PairingPlan::Publish { worker, .. } => assert!(worker.is_empty()),
            _ => panic!("expected a key-clear publication"),
        }

        // With the owner restored, the entry is ours: its worker is live and the key is
        // already clear, so nothing is published.
        std::fs::write(
            cashpilot_desktop_runtime::client_id::ClientIdentity::file_path(dir.path()),
            &original,
        )
        .unwrap();
        assert!(matches!(
            plan_settings_pairing("en", dir.path(), &kc, &cfg, "", false, "", true).unwrap(),
            PairingPlan::NoOp
        ));
    }

    /// config.json names a revision whose publication has not completed: a later
    /// publication must leave that revision's credential and staging record intact,
    /// so completing it still finds its key.
    #[test]
    fn r15_publication_refuses_while_config_names_an_uncompleted_revision() {
        // 1. The uncompleted revision staged its key in the shared entry (the review's case:
        //    a rejected oversized key must not delete it first).
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let staged = r14_tagged_credential("rev-b", "", "en-b", &owner);
        let kc = SharedSlots::with(ACCOUNT_PAIRING_ALT, &staged);
        write_staged_marker(dir.path(), ACCOUNT_PAIRING_ALT, "rev-b", &owner).unwrap();
        let cfg_b = DesktopConfig {
            mode: "lead".to_owned(),
            pairing_revision: "rev-b".to_owned(),
            first_run_complete: true,
            ..DesktopConfig::default()
        };
        save_config(dir.path(), &cfg_b).unwrap();
        assert!(read_pairing_file(dir.path()).unwrap().is_none());

        let (mut cfg, _) = load_config(dir.path()).unwrap();
        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "",
            &"k".repeat(PAIRING_CREDENTIAL_LIMIT + 1),
            "",
            false,
            write_file_atomic,
        )
        .expect_err("a publication over an uncompleted revision must be refused");
        assert!(err.contains("has not completed"), "unexpected error: {err}");
        assert_eq!(
            kc.entry(ACCOUNT_PAIRING_ALT).as_deref(),
            Some(staged.as_str())
        );
        assert_eq!(
            read_staged_marker(dir.path()).unwrap().unwrap().revision,
            "rev-b"
        );
        assert_eq!(load_config(dir.path()).unwrap().0.pairing_revision, "rev-b");

        // Completing the earlier publication keeps its key.
        let rec = complete_interrupted_publication_locked(dir.path(), &kc, &Ok(None), false)
            .unwrap()
            .expect("the earlier publication completes");
        assert_eq!(rec.revision, "rev-b");
        let (_, cred) = read_pairing_owned_with_backend(dir.path(), &kc)
            .unwrap()
            .unwrap();
        assert_eq!(cred.expect("rev-b credential").enrolment, "en-b");
        assert!(read_staged_marker(dir.path()).unwrap().is_none());

        // 2. The uncompleted revision's key sits only in this folder's fallback file.
        let dir = tempfile::TempDir::new().unwrap();
        let owner = pairing_owner_id(dir.path());
        let fallback_b = r14_tagged_credential("rev-b", "", "en-b", &owner);
        std::fs::write(dir.path().join(FALLBACK_PAIRING_ALT), &fallback_b).unwrap();
        save_config(dir.path(), &cfg_b).unwrap();
        let kc = SharedSlots::default();
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "",
            "",
            "en-a",
            "",
            false,
            write_file_atomic,
        )
        .expect_err("a publication over an uncompleted revision must be refused");
        assert!(err.contains("has not completed"), "unexpected error: {err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(FALLBACK_PAIRING_ALT)).unwrap(),
            fallback_b
        );
        assert!(kc.entry(ACCOUNT_PAIRING_ALT).is_none());
        assert!(read_pairing_file(dir.path()).unwrap().is_none());
    }

    /// A publication that wrote only this folder's fallback file and then failed before
    /// it committed removes the key it wrote; a committed one keeps it.
    #[test]
    fn r15_failed_fallback_only_publication_removes_its_uncommitted_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let url = "https://hub.example.test:8443";
        // The next publication uses ACCOUNT_PAIRING, which holds an untagged legacy entry,
        // so the credential goes to FALLBACK_PAIRING only.
        let mut cfg = seed_pairing(dir.path(), "rev-1", url, true);
        let legacy = untagged_credential("rev-0");
        let kc = SharedSlots::with(ACCOUNT_PAIRING, &legacy);

        let err = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            url,
            "en-new",
            "",
            false,
            |_, _| Err("injected".to_owned()),
        )
        .expect_err("the injected pairing.json failure must fail the publication");
        assert!(err.contains("injected"), "unexpected error: {err}");
        assert!(
            !dir.path().join(FALLBACK_PAIRING).exists(),
            "the uncommitted key must not stay in the fallback file"
        );
        assert_eq!(kc.entry(ACCOUNT_PAIRING).as_deref(), Some(legacy.as_str()));
        assert_eq!(
            read_pairing_file(dir.path()).unwrap().unwrap().revision,
            "rev-1"
        );
        assert_eq!(load_config(dir.path()).unwrap().0.pairing_revision, "rev-1");

        // Positive control: the same publication committed keeps its fallback key.
        let (mut cfg, _) = load_config(dir.path()).unwrap();
        let rev = publish_pairing_locked_with(
            dir.path(),
            &kc,
            &Ok(None),
            false,
            &mut cfg,
            "rev-1",
            url,
            "en-new",
            "",
            false,
            write_file_atomic,
        )
        .unwrap();
        let (stored, _) = parse_stored_pairing_credential(
            &std::fs::read_to_string(dir.path().join(FALLBACK_PAIRING)).unwrap(),
        )
        .unwrap();
        assert_eq!(stored.revision, rev);
        assert_eq!(stored.enrolment, "en-new");
        assert_eq!(kc.entry(ACCOUNT_PAIRING).as_deref(), Some(legacy.as_str()));
    }
}
