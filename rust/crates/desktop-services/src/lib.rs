//! Desktop service lifecycle, preflight, custom services, drift, image updates, and Compose export
//! (`cashpilot-desktop-services`).
//!
//! Owns B19b rows: S01–S05, S11–S25, S28–S31, and B11, built against `cashpilot-desktop-app`
//! traits and fakes.

#![deny(unsafe_code)]

pub mod catalog_ops;
pub mod catalog_view;
pub mod compose;
pub mod deploy_rules;
pub mod image_updates;
pub mod lifecycle;
pub mod preflight;
pub mod scaling;

pub use catalog_ops::{
    CUSTOM_DEFAULT_MEM_LIMIT, CUSTOM_PREFIX, CustomDefinition, CustomEnv, CustomEnvView,
    CustomServiceView, DesktopCatalogProvider, ServiceRecord, custom_as_service,
    custom_image_warnings, custom_view, custom_volume_name, is_custom_slug, make_custom_slug,
    parse_catalog_docker, service_from_catalog, split_image_ref, validate_custom,
    validate_image_ref,
};
pub use compose::{ComposeOptions, generate_compose, host_arch_family, write_compose_file};
pub use image_updates::{
    ActiveUpdateRun, DEFAULT_HOUR, DEFAULT_SETTLE_SECONDS, IMAGE_UPDATE_HISTORY_LIMIT,
    ImageUpdateApp, ImageUpdateGuard, ImageUpdateRecord, ImageUpdateRow, ImageUpdatesView,
    MODE_AUTO, MODE_NOTIFY, MODE_OFF, RESULT_AVAILABLE, RESULT_CURRENT, RESULT_ERROR,
    RESULT_FAILED, RESULT_HELD, RESULT_OFF, RESULT_PINNED, RESULT_ROLLED_BACK, RESULT_SKIPPED,
    RESULT_UNKNOWN, RESULT_UPDATED, UPDATE_GAP, anything_on, effective_mode, image_update_seen,
    is_due, normalize, today_str, validate_and_merge,
};
pub use lifecycle::{DeployOptions, IsolationResult, RemovalRequest};
pub use preflight::{
    FleetPeer, LineScore, PreflightFinding, PreflightInput, PreflightReport,
    VERDICT_CHECK_YOURSELF, VERDICT_EARNS_NOTHING, VERDICT_LOOKS_FINE, VERDICT_REDUCED, assess,
};

use cashpilot_catalog::Catalog;
use cashpilot_desktop_app::i18n::{join, say};
use cashpilot_desktop_app::{
    Back, ContainerError, ContainerRuntime, ContainerStats, DeploySpec, DeploymentRecord,
    DesktopApp, DirectHold, DirectSettled, FenceNetwork, HeldSlug, HiddenTexts, HoldStep,
    LocalImage, MountSpec, NOT_ON_NETWORK, RemovalPlan, RemovalResult, RemoveOptions, SlugLocker,
    SlugReleaseGuard, StartGate, StopNote, WalletFile, WalletReport, WalletWords, Work,
    list_credential_slugs,
};
use cashpilot_desktop_earnings::{redact_url_secrets, scrub_credentials};
use cashpilot_desktop_runtime::config::{ImageUpdates, load_config};
use cashpilot_desktop_runtime::service_lock::USER_WAIT;
use cashpilot_docker_engine::{
    ContainerShape, DEFAULT_STOP_TIMEOUT_SECS, HostGpus, LABEL_CPU_SHARES_HINT, LABEL_CUSTOM,
    LABEL_DISABLE_INIT_HINT, LABEL_ENTRYPOINT_HINT, LABEL_FENCE_GATED, LABEL_MEM_LIMIT_HINT,
    LABEL_MEM_RESERVATION_HINT, LABEL_OOM_SCORE_ADJ_HINT, LABEL_RUNTIME_HINT, build_gpu_resources,
    container_name, image_for_arch, is_allowed_device, read_host_gpus, secretenv, shape_drift,
    shape_fingerprint,
};
use cashpilot_docker_engine::{
    ENV_WALLET_PHRASE, ENV_WALLET_STORED, IMAGE_UPDATE_UNDONE_PREFIX, LABEL_HEALTH_SIGNALS_HINT,
    LABEL_NETWORK_MODE_HINT, LABEL_SEED_FILE_HINT, LABEL_SERVICE, LABEL_WALLET_MODE_HINT,
    check_wallet_request, is_volumes_left, normalize_phrase, only_on_fence,
};
use chrono::{DateTime, Local};
use rusqlite::OptionalExtension;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// A deploy that runs and is recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct Deployed {
    pub record: DeploymentRecord,
    pub logins: Logins,
    /// Volumes of copies that are gone, which Docker kept. One text for the user each.
    pub volumes_left: Vec<String>,
    /// `None`: the service keeps no wallet in a file.
    pub wallet: Option<WalletReport>,
    pub used: UsedLogins,
}

/// The logins that the containers of a deploy got. The saved ones can be newer by now.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct UsedLogins(pub BTreeMap<String, String>);

impl std::fmt::Debug for UsedLogins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UsedLogins(<redacted>)")
    }
}

/// What a deploy did with the logins that it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Logins {
    /// None were given, the service is one of the user's own, or no new copy was started.
    #[default]
    NotAsked,
    Saved,
    /// The user saved others since the deploy was asked for, and those stay.
    NewerKept,
    /// The text for the user.
    NotSaved(String),
}

/// How far a deploy came that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reached {
    /// It was refused before anything was touched.
    Refused,
    /// It tried something, and no new copy was started.
    NothingNew,
    /// At least the first copy was started with the new values.
    Started,
    /// Docker does not say whether a new copy was started.
    Unknown,
}

/// A deploy that failed. The message has none of the secrets that Docker got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployFailure {
    pub message: String,
    pub reached: Reached,
    pub logins: Logins,
    /// What it did with the wallet, when the first copy was started.
    pub wallet: Option<WalletReport>,
    /// The engine's detail when it undid an image update whose new build failed its check (Go
    /// `runtime.ImageUpdateUndone`).
    pub undone: Option<String>,
}

/// Why the steps of a deploy ended.
struct Stopped {
    message: String,
    undone: Option<String>,
}

impl From<String> for Stopped {
    fn from(message: String) -> Self {
        Self {
            message,
            undone: None,
        }
    }
}

/// The step that a deploy is at.
#[derive(Debug, Default)]
enum Step {
    #[default]
    Checks,
    /// The copy that ran through a proxy goes.
    LeavesProxy,
    /// The first copy is deployed. The container before it, `None` when there was none.
    First(Option<String>),
    Started,
}

/// What a deploy did until now.
#[derive(Default)]
struct SoFar {
    step: Step,
    /// What no text may show.
    secrets: BTreeSet<String>,
    /// No other task shows them either.
    hidden: Option<HiddenTexts>,
    /// The logins to save once a copy runs: the values, the key that the store keeps, and how
    /// many times the user had saved logins before.
    form: Option<(BTreeMap<String, String>, String, u64)>,
    wallet: Option<WalletReport>,
}

/// The detail of an undone image update, read from the error's variant and inner text, not
/// its `Display`, which is for the user (Go `ImageUpdateUndone`,
/// runtime/imageupdate.go:171-176, matched with `errors.As`).
fn image_update_undone_detail(err: &cashpilot_desktop_app::ContainerError) -> Option<&str> {
    match err {
        cashpilot_desktop_app::ContainerError::Failed(msg) => {
            msg.strip_prefix(IMAGE_UPDATE_UNDONE_PREFIX)
        }
        _ => None,
    }
}

/// It runs as a program of this computer, not in Docker (Go `NativeRuntimeKind`).
fn is_program(row: &DeploymentRecord) -> bool {
    row.runtime == "native"
}

/// What the user waits at least on top of the stop timeout, and what the app's own work may take
/// or wait on top of it.
const USER_ROOM: Duration = Duration::from_secs(180);
const OWN_ROOM: Duration = Duration::from_secs(120);
/// How long [`ServiceManager::refresh_deployments`] may hold the services.
const REFRESH_LIMIT: Duration = Duration::from_secs(30);
/// How long [`ServiceManager::refresh_deployments`] waits for the figures after that. The runtime
/// gives up on a container earlier and says what it has; this is for one that does not answer.
const USAGE_LIMIT: Duration = Duration::from_secs(20);
/// After this time a person who waits for another change reads that.
const SAY_WAITING: Duration = Duration::from_secs(1);

/// A change that has the lock of its service. When the app closes, it waits for the end of this:
/// an undo starts the version from before, and the store records what happened.
struct Alone {
    _guard: SlugReleaseGuard,
    _work: Work,
}

/// What a pass of [`ServiceManager::hold_direct_on`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// What it could not settle, for the user. A later pass tries again.
    pub left: Vec<String>,
    /// Nothing that may not run is unknown: Docker said which containers there are, or was not
    /// asked, because everything may run.
    pub listed: bool,
}

/// High-level service manager coordinating `DesktopApp`, catalog overlay, `SlugLocker`,
/// `ContainerRuntime`, `LanFence`, and background image updates.
pub struct ServiceManager {
    app: Arc<DesktopApp>,
    catalog: Arc<DesktopCatalogProvider>,
    locker: SlugLocker,
    update_guard: ImageUpdateGuard,
    /// One pass of [`Self::hold_direct`] at a time, with what the bell says after it.
    hold_lock: tokio::sync::Mutex<()>,
    /// Held from a fence check to the start or deploy of a fence-gated container, and around
    /// `enable_isolation`'s enable, so a fence change cannot land between them (Go
    /// `fence.reconcileMu`, `runtime.go:456-463, 859-880`). The `LanFence` trait has no
    /// lock of its own, so this one covers only this manager's calls.
    fence_lock: tokio::sync::Mutex<()>,
    /// Builds undone in this run of the app, by `slug\0image` (Go `imageupdates.Holds`).
    update_holds: std::sync::Mutex<BTreeMap<String, ImageUpdateRecord>>,
    /// How often the user did not want these copies to run, so that a start which waited can tell:
    /// by service, the first and the last copy.
    user_stops: std::sync::Mutex<BTreeMap<(String, u32, u32), u64>>,
    /// Containers that the user wants to run, by name, with their service: the note of an earlier
    /// stop could not be removed. The next pass of [`Self::hold_direct`] tries again.
    still_noted: std::sync::Mutex<BTreeMap<String, String>>,
    /// One reading of the user's own services at a time.
    own_reload: std::sync::Mutex<()>,
    /// Why they could not be read the last time, so that it is told once.
    own_unread: std::sync::Mutex<String>,
    measured: std::sync::Mutex<Measured>,
    /// Pause after each update deploy (Go `imageupdates.Gap`, 60 s).
    update_gap: std::sync::Mutex<Duration>,
    /// Runs just before a deploy saves its form, so a test can save in between.
    #[cfg(test)]
    before_deploy_save: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Runs just before a pass records what it stopped, so a test can look at the lock.
    #[cfg(test)]
    before_hold_record: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

/// The CPU in percent and the memory in MB of a container, each as far as it was read.
type Usage = (Option<f64>, Option<f64>);

/// The newest read of what the containers use. A slow one began before a later one did, so it must
/// not bring back figures from before a stop.
#[derive(Default)]
struct Measured {
    /// How many reads began.
    begun: u64,
    /// Which of them is shown.
    of: u64,
    /// What the copies 2 and up used then, by container. [`DesktopApp::note_usage`] has the first.
    copies: BTreeMap<String, Usage>,
}

fn usage_of(read: &ContainerStats) -> Usage {
    (
        read.cpu_known.then_some(read.cpu_percent),
        read.memory_known.then_some(read.memory_mb),
    )
}

/// The container that a start by the user found, before the fence repaired its network.
struct FirstTry {
    id: String,
    /// See [`cashpilot_desktop_app::ContainerDetails::started_at`].
    started_at: String,
}

/// The user started `name`, whose last deploy did not finish.
fn runs_again(name: &str) -> String {
    say("go.runtime.start.undone", &[("name", name)])
}

/// The same, but what the user asked for was not done with the previous version, and `why`.
/// `back` says what it is now.
fn is_back(name: &str, back: &Back, why: &str) -> String {
    let key = if *back == Back::Runs {
        "go.runtime.start.backRuns"
    } else {
        "go.runtime.start.backNot"
    };
    say(key, &[("name", name), ("why", why)])
}

/// Go go.runtime.deploy.checkBeforeStart.
fn check_failed(name: &str, e: &ContainerError) -> String {
    if *e == ContainerError::Cancelled {
        return e.to_string();
    }
    format!(
        "{}: {e}",
        say("go.runtime.deploy.checkBeforeStart", &[("name", name)])
    )
}

/// Shows what the runtime could not do when this ends, however it ends.
struct Warnings<'a>(&'a ServiceManager);

impl Drop for Warnings<'_> {
    fn drop(&mut self) {
        self.0.show_warnings();
    }
}

impl ServiceManager {
    /// Create a new `ServiceManager` backed by `app` and a loaded `Catalog`.
    pub fn new(app: Arc<DesktopApp>, catalog: Arc<Catalog>) -> Self {
        let locker = app.slug_locker().clone();
        Self {
            app,
            catalog: Arc::new(DesktopCatalogProvider::new(catalog)),
            locker,
            update_guard: ImageUpdateGuard::new(),
            hold_lock: tokio::sync::Mutex::new(()),
            fence_lock: tokio::sync::Mutex::new(()),
            update_holds: std::sync::Mutex::new(BTreeMap::new()),
            user_stops: std::sync::Mutex::new(BTreeMap::new()),
            still_noted: std::sync::Mutex::default(),
            own_reload: std::sync::Mutex::default(),
            own_unread: std::sync::Mutex::default(),
            measured: std::sync::Mutex::default(),
            update_gap: std::sync::Mutex::new(image_updates::UPDATE_GAP),
            #[cfg(test)]
            before_deploy_save: std::sync::Mutex::new(None),
            #[cfg(test)]
            before_hold_record: std::sync::Mutex::new(None),
        }
    }

    /// Create a `ServiceManager` sharing an existing [`DesktopCatalogProvider`]
    /// (for wiring the same provider into `DesktopApp`'s `Engines.catalog`).
    pub fn with_catalog_provider(
        app: Arc<DesktopApp>,
        catalog: Arc<DesktopCatalogProvider>,
    ) -> Self {
        let locker = app.slug_locker().clone();
        Self {
            app,
            catalog,
            locker,
            update_guard: ImageUpdateGuard::new(),
            hold_lock: tokio::sync::Mutex::new(()),
            fence_lock: tokio::sync::Mutex::new(()),
            update_holds: std::sync::Mutex::new(BTreeMap::new()),
            user_stops: std::sync::Mutex::new(BTreeMap::new()),
            still_noted: std::sync::Mutex::default(),
            own_reload: std::sync::Mutex::default(),
            own_unread: std::sync::Mutex::default(),
            measured: std::sync::Mutex::default(),
            update_gap: std::sync::Mutex::new(image_updates::UPDATE_GAP),
            #[cfg(test)]
            before_deploy_save: std::sync::Mutex::new(None),
            #[cfg(test)]
            before_hold_record: std::sync::Mutex::new(None),
        }
    }

    /// Change the pause after each image-update deploy (tests).
    pub fn set_update_gap(&self, gap: Duration) {
        if let Ok(mut g) = self.update_gap.lock() {
            *g = gap;
        }
    }

    pub fn catalog_provider(&self) -> Arc<DesktopCatalogProvider> {
        Arc::clone(&self.catalog)
    }

    pub fn locker(&self) -> &SlugLocker {
        &self.locker
    }

    /// The lock of `slug` for a change that a person asked for. It waits for the change before
    /// it, and when that lasts too long, nothing was changed.
    async fn lock_for_user(&self, slug: &str) -> Result<(HeldSlug, Alone), String> {
        let stop = Duration::from_secs(u64::from(self.stop_timeout_for(slug)));
        let lock = self.lock_within(slug, USER_WAIT.max(stop + USER_ROOM));
        tokio::pin!(lock);
        if let Ok(lock) = tokio::time::timeout(SAY_WAITING, &mut lock).await {
            return lock;
        }
        let waiting = say("go.runtime.lock.waiting", &[("name", slug)]);
        self.app.emit_notice("containers", &waiting);
        lock.await
    }

    async fn lock_within(&self, slug: &str, limit: Duration) -> Result<(HeldSlug, Alone), String> {
        // Before the lock, so that the user reads that the app closes, and not that it is busy.
        let work = self.app.running().begin()?;
        let cancel = self.app.cancellation_token();
        let lock = self.locker.lock(slug, limit, &cancel).await;
        let (held, guard) = lock.map_err(|e| e.to_string())?;
        let alone = Alone {
            _guard: guard,
            _work: work,
        };
        Ok((held, alone))
    }

    /// Reload stored custom services from SQLite into the masked catalog overlay, and the names and
    /// images that the app keeps for the bell and for "update available".
    pub fn reload_custom_overlay(&self) -> Result<(), String> {
        self.app.ready()?;
        // Of two at a time, the one that read the older rows must not be the last to write.
        let _one = self
            .own_reload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let defs = catalog_ops::load_custom_definitions(&self.app)?;
        let masked: Vec<ServiceRecord> = defs
            .into_iter()
            .map(|(slug, def)| custom_as_service(&slug, &def, false))
            .collect();
        if self.catalog.set_custom(masked) {
            self.app.read_catalog_again()?;
        }
        Ok(())
    }

    /// The services of the user for the window, as they are saved now. When they cannot be read,
    /// the user is told once and what was read before stays, and the next call tries again (Go
    /// `loadCustom` and `retryCustom`).
    pub fn own_services(&self) -> Vec<serde_json::Value> {
        let why = self.reload_custom_overlay().err().unwrap_or_default();
        let mut told = self
            .own_unread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let new = !why.is_empty() && *told != why;
        told.clone_from(&why);
        drop(told);
        if new {
            self.emit_error("catalog", &why);
        }
        self.catalog.own().iter().map(catalog_view::own).collect()
    }

    // --- S01 / S02: Catalog ---

    /// S01: List visible catalog services and user custom services.
    pub fn list_services(&self) -> Result<Vec<ServiceRecord>, String> {
        self.app.ready()?;
        Ok(self.catalog.list_visible())
    }

    /// S02: Return one service by slug.
    pub fn get_service(&self, slug: &str) -> Result<ServiceRecord, String> {
        self.app.ready()?;
        self.catalog
            .get(slug)
            .ok_or_else(|| say("go.services.unknownService", &[("slug", slug)]))
    }

    // --- S03: Preflight ---

    /// S03: Assess pre-deploy findings for `slug` on this machine.
    /// `in_docker`: it would run there. A program needs no Docker, and has no image to compare.
    pub async fn preflight_service(
        &self,
        slug: &str,
        daemon_arch: &str,
        line: Option<LineScore>,
        in_docker: bool,
    ) -> Result<PreflightReport, String> {
        self.app.ready()?;
        let mut svc = self.get_service(slug)?;
        if !in_docker {
            svc.docker.image.clear();
            svc.docker.image_by_arch.clear();
        }
        let fleet = self.load_fleet_peers()?;
        let status = self.app.runtime_status().await;
        let runtime_gap = if status.available || !in_docker {
            String::new()
        } else if !status.message.is_empty() {
            status.message
        } else {
            "Container runtime is not available.".to_owned()
        };
        Ok(preflight::assess(PreflightInput {
            service: svc,
            fleet,
            daemon_arch: daemon_arch.to_owned(),
            runtime_gap,
            line,
        }))
    }

    fn load_fleet_peers(&self) -> Result<Vec<FleetPeer>, String> {
        self.app.with_store(|store| {
            let mut stmt = store
                .connection()
                .prepare("SELECT name, services FROM fleet_devices ORDER BY name")
                .map_err(|e| format!("prepare fleet_devices: {e}"))?;
            let rows = stmt
                .query_map([], |row| {
                    let name: String = row.get(0)?;
                    let svcs_json: String = row.get(1)?;
                    let services: Vec<String> =
                        serde_json::from_str(&svcs_json).unwrap_or_default();
                    Ok(FleetPeer { name, services })
                })
                .map_err(|e| format!("query fleet_devices: {e}"))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("read fleet_devices row: {e}"))
        })?
    }

    // --- S04 / S05: Deploy ---

    /// S04: Deploy a service directly on this machine. The logins in `values` are saved once a copy
    /// runs with them. What happened is said under the lock of the service, and each failure is
    /// also shown, both without a secret (Go `deployVia`, `app.go:1933-1997`).
    pub async fn deploy(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
        opts: DeployOptions,
    ) -> Result<Deployed, DeployFailure> {
        // An image update is the app's own, and another run follows.
        let own = opts.expect_image.is_some();
        let ended = opts.ended.clone();
        let mut so_far = SoFar::default();
        let done = self.deploy_locked(slug, values, opts, &mut so_far).await;
        // Before `so_far` goes: from then on nobody knows what was typed.
        self.show_warnings();
        let logins = match &done {
            Ok(done) => {
                if !done.volumes_left.is_empty() {
                    self.app.emit_error("deploy", &done.volumes_left.join("\n"));
                }
                &done.logins
            }
            Err(failed) => {
                // The user ended it: whoever waits for the deploy reads that, and nobody else.
                let ended = ended.is_some_and(|ended| ended.is_cancelled());
                if !(own || ended) || failed.reached != Reached::Refused {
                    self.app.emit_error("deploy", &failed.message);
                }
                &failed.logins
            }
        };
        if let Logins::NotSaved(why) = logins {
            self.app.emit_error("credentials", why);
        }
        done
    }

    async fn deploy_locked(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
        opts: DeployOptions,
        so_far: &mut SoFar,
    ) -> Result<Deployed, DeployFailure> {
        let lock = async {
            self.app.ready()?;
            if opts.expect_image.is_some() {
                let stop = Duration::from_secs(u64::from(self.stop_timeout_for(slug)));
                self.lock_within(slug, OWN_ROOM + stop).await
            } else {
                self.lock_for_user(slug).await
            }
        };
        let (held, _guard) = lock.await.map_err(|message| DeployFailure {
            message,
            reached: Reached::Refused,
            logins: Logins::NotAsked,
            wallet: None,
            undone: None,
        })?;
        let failed = match self.deploy_steps(&held, slug, values, opts, so_far).await {
            Ok(done) => return Ok(done),
            Err(failed) => failed,
        };
        let reached = match &so_far.step {
            Step::Checks => Reached::Refused,
            Step::LeavesProxy => Reached::NothingNew,
            Step::First(before) => self.new_copy_started(slug, before.as_deref()).await,
            Step::Started => Reached::Started,
        };
        let mut message = failed.message;
        let mut logins = Logins::NotAsked;
        if reached == Reached::Started {
            logins = self.save_logins(slug, so_far);
        } else if reached == Reached::Unknown {
            let may_run = say("go.runtime.recover.newMayRun", &[]);
            if !message.contains(&may_run) {
                message = join(&message, &may_run);
            }
            if so_far.form.is_some() {
                message = join(&message, &say("go.app.lead.credentialsNotSaved", &[]));
            }
        }
        let clean = |text: &str| without_values(text, &so_far.secrets);
        Err(DeployFailure {
            message: clean(&message),
            reached,
            logins,
            undone: failed.undone.as_deref().map(clean),
            wallet: so_far.wallet.clone(),
        })
    }

    /// After a deploy of the first copy that failed. `before`: the container before it.
    async fn new_copy_started(&self, slug: &str, before: Option<&str>) -> Reached {
        let runtime = &self.app.engines().runtime;
        // The app may be closing, and the user has to know this all the same.
        let cancel = CancellationToken::new();
        let name = container_name(slug, 1);
        if runtime.deploy_is_open(&name, cancel.clone()).await {
            return Reached::Unknown;
        }
        let now = match runtime.inspect(slug, 1, cancel).await {
            Ok(c) => Some(c.container_id),
            Err(ContainerError::NotFound(_)) => None,
            Err(_) => return Reached::Unknown,
        };
        if before == now.as_deref() {
            Reached::NothingNew
        } else {
            Reached::Unknown
        }
    }

    /// Save the logins of a deploy whose first copy was started, and only if the user saved none
    /// since it was asked for (Go `saveLocalDeployCredentials`, `app_credentials.go:153-168`). A
    /// typed wallet seed is not among them, and one from an earlier Desktop version stays in the
    /// store (Go `CredentialsToSave`, `services/wallet.go:40-54`).
    fn save_logins(&self, slug: &str, so_far: &mut SoFar) -> Logins {
        let Some((values, keep_key, seen)) = so_far.form.take() else {
            return Logins::NotAsked;
        };
        #[cfg(test)]
        if let Some(hook) = self.before_deploy_save.lock().unwrap().as_ref() {
            hook();
        }
        let saved = self.app.lock_explicit_credential_saves().and_then(|saves| {
            if saves.get(slug).copied().unwrap_or(0) != seen {
                return Ok(Logins::NewerKept);
            }
            let saved = self.app.save_credentials_keeping(slug, &values, &keep_key);
            saved.map(|()| Logins::Saved).map_err(|e| e.to_string())
        });
        saved.unwrap_or_else(|e| {
            let text = say("go.app.credentials.deployedNotSaved", &[]);
            Logins::NotSaved(without_values(&format!("{text}: {e}"), &so_far.secrets))
        })
    }

    /// Save the logins `values` that a deploy without Docker ran with. `seen`: how many times the
    /// user had saved logins before it.
    pub fn save_deployed_logins(
        &self,
        svc: &ServiceRecord,
        values: &BTreeMap<String, String>,
        seen: u64,
    ) -> Logins {
        if values.is_empty() {
            return Logins::NotAsked;
        }
        let (form, keep_key) = deploy_rules::credentials_to_save(svc, values);
        let mut done = SoFar {
            secrets: secrets_of(Some(svc), values),
            form: Some((form, keep_key, seen)),
            ..SoFar::default()
        };
        self.save_logins(&svc.slug, &mut done)
    }

    /// `text` without the logins of `slug`, as they are or encoded.
    pub fn without_secrets(&self, slug: &str, text: &str) -> String {
        let svc = self.resolve_deploy_service(slug).ok();
        let saved = self.app.get_credentials(slug).unwrap_or_default();
        let text = without_values(text, &secrets_of(svc.as_ref(), &saved));
        self.app.without_hidden(&text)
    }

    /// `text` of Docker or of a file, which can be about any container: without the logins of
    /// every service.
    pub fn without_any_secret(&self, text: &str) -> String {
        let known = self.app.with_store(list_credential_slugs);
        let mut slugs = known.ok().and_then(Result::ok).unwrap_or_default();
        let custom = catalog_ops::load_custom_definitions(&self.app).unwrap_or_default();
        slugs.extend(custom.into_iter().map(|(slug, _)| slug));
        let mut text = redact_url_secrets(text);
        for slug in slugs {
            text = self.without_secrets(&slug, &text);
        }
        self.app.without_hidden(&text)
    }

    /// Show an error that Docker or a file gave.
    fn emit_error(&self, what: &str, text: &str) {
        self.app.emit_error(what, &self.without_any_secret(text));
    }

    /// From now on no text has the secrets of `started`: the environment of containers, each with
    /// its service. They can be older than the saved logins.
    pub fn hide_environments(&self, started: &[(String, BTreeMap<String, String>)]) -> HiddenTexts {
        let mut hidden = BTreeSet::new();
        for (slug, env) in started {
            let svc = self.resolve_deploy_service(slug).ok();
            let fields = svc.as_ref().map_or(&[][..], |svc| &svc.docker.env[..]);
            let known = |key: &String| fields.iter().any(|f| f.key == *key);
            // The image sets short ones of its own, for example a language or a home folder.
            let mut env = env.clone();
            env.retain(|key, value| known(key) || value.chars().count() >= 8);
            hidden.extend(secrets_of(svc.as_ref(), &env));
        }
        self.app
            .hide_in_texts(move |text| without_values(text, &hidden))
    }

    /// The words of the wallet that `slug` keeps in a file (Go `RevealWalletSeed`,
    /// `services/wallet.go:148-161`). This only reads. The caller asks the owner first, and shows
    /// the words to nobody else.
    pub async fn read_wallet_words(&self, slug: &str) -> Result<WalletWords, String> {
        self.app.ready()?;
        let svc = self.get_service(slug)?;
        let Some(hint) = deploy_rules::seed_file_hint(&svc) else {
            return Err(say("go.services.wallet.noSeed", &[("name", &svc.name)]));
        };
        let file = WalletFile {
            service: &svc.name,
            path: &hint.path,
            key: &hint.key,
        };
        let cancel = self.app.cancellation_token();
        let runtime = &self.app.engines().runtime;
        let words = runtime.read_wallet_words(slug, file, cancel).await;
        words.map_err(|e| self.without_secrets(slug, &e.to_string()))
    }

    async fn deploy_steps(
        &self,
        held: &HeldSlug,
        slug: &str,
        values: &BTreeMap<String, String>,
        opts: DeployOptions,
        so_far: &mut SoFar,
    ) -> Result<Deployed, Stopped> {
        // What another action changed until it let go of the service counts.
        self.reload_custom_overlay()?;

        let svc = self.resolve_deploy_service(slug)?;
        // m-a: match Go catalog.go:1056 retired status set (dead | broken | dropped).
        if deploy_rules::is_retired_status(&svc.status) {
            let status = format!("{:?}", svc.status);
            return Err(say(
                "go.services.retired",
                &[("name", &svc.name), ("status", &status)],
            )
            .into());
        }
        if svc.raw["manual_only"].as_bool().unwrap_or(false)
            || svc.raw["docker"]["manual_only"].as_bool().unwrap_or(false)
        {
            return Err(say("go.services.manual", &[("name", &svc.name)]).into());
        }

        let left_proxy = lifecycle::check_direct_allowed(&self.app, slug, opts.leave_route)
            .map_err(|e| e.message)?;

        // Go `startDeploy` (`app.go:1832-1840`): the explicit saves until the user asked for this
        // deploy, so a save made while it waits or runs wins over its form.
        let start_saves = match opts.saves_seen {
            Some(seen) => seen,
            None => {
                let saves = self.app.lock_explicit_credential_saves()?;
                saves.get(slug).copied().unwrap_or(0)
            }
        };
        let device_hostname = cashpilot_desktop_app::device_hostname();
        // m-g: propagate credential store errors instead of deploying with empty credentials.
        let saved_creds = self
            .app
            .get_credentials(slug)
            .map_err(|e| format!("read saved credentials for {slug}: {e}"))?;
        // N5 / M13 / m-c: skip seed_file items, filter to catalog-declared keys, validate required & pattern.
        let env =
            deploy_rules::build_and_validate_env(&svc, &saved_creds, values, &device_hostname);
        for of in [&saved_creds, values] {
            so_far.secrets.extend(secrets_of(Some(&svc), of));
        }
        let words = &opts.wallet_phrase;
        let words = [words.clone(), normalize_phrase(words)];
        so_far.secrets.extend(words);
        let secrets = so_far.secrets.clone();
        let filter = move |text: &str| without_values(text, &secrets);
        so_far.hidden = Some(self.app.hide_in_texts(filter));
        let env = env?;
        // The logins that go into a file in the container, if the user chose that.
        let covered = secretenv::SecretService::from_catalog(&svc.raw, svc.custom);
        let mut keys_in_file = secretenv::keys_in_file(&covered, slug);
        keys_in_file.retain(|key| env.get(key).is_some_and(|v| !v.is_empty()));
        if !keys_in_file.is_empty() {
            self.app.reload_config_off_worker().await?;
            if !self.app.secret_files()? {
                keys_in_file.clear();
            }
        }
        if !values.is_empty() && !is_custom_slug(slug) {
            let (form, keep_key) = deploy_rules::credentials_to_save(&svc, values);
            so_far.form = Some((form, keep_key, start_saves));
        }

        // M13 / R3-2: the wallet request. The seed never enters the environment or the
        // store; the engine writes it into the data volume (Go walletFor,
        // services/wallet.go:62-90, runtime/seedfile.go). A typed or stored phrase reaches
        // the engine in reserved keys it strips before any create.
        let seed_hint = deploy_rules::seed_file_hint(&svc);
        let mut wallet_env = BTreeMap::new();
        if let Some(hint) = &seed_hint {
            let stored = values
                .get(&hint.env_key)
                .filter(|v| !v.trim().is_empty())
                .or_else(|| saved_creds.get(&hint.env_key))
                .cloned()
                .unwrap_or_default();
            check_wallet_request(hint, &opts.wallet_mode, &opts.wallet_phrase)
                .map_err(|e| e.to_string())?;
            if !opts.wallet_phrase.trim().is_empty() {
                wallet_env.insert(ENV_WALLET_PHRASE.to_owned(), opts.wallet_phrase.clone());
            }
            if !stored.trim().is_empty() {
                wallet_env.insert(ENV_WALLET_STORED.to_owned(), stored);
            }
        }

        // Resolve image and instance count.
        let existing = lifecycle::get_deployment(&self.app, slug)?;
        // It would be a second one on this computer, with another identity.
        if existing.as_ref().is_some_and(is_program) {
            let name = [("name", svc.name.as_str())];
            return Err(say("go.runtime.native.noContainer", &name).into());
        }
        if (svc.custom || is_custom_slug(slug))
            && opts.image.as_ref().is_some_and(|s| !s.trim().is_empty())
        {
            return Err(say("go.services.customImageInForm", &[]).into());
        }
        let custom_image = match &opts.image {
            Some(img) if img.trim().is_empty() => String::new(),
            Some(img) => {
                validate_image_ref(img)?;
                img.trim().to_owned()
            }
            None => existing
                .as_ref()
                .map(|d| d.custom_image.clone())
                .unwrap_or_default(),
        };

        // The catalog's review is of its own image, so no other gets what that one is trusted with
        // (Go `manager.go:554-565`).
        if !custom_image.is_empty() {
            let of = [("name", svc.name.as_str())];
            if svc.docker.fence_gated {
                return Err(say("go.services.pinnedNetAdmin", &of).into());
            }
            if svc.docker.gpu.is_some() {
                return Err(say("go.services.pinnedGPU", &of).into());
            }
        }

        let cancel = self.app.cancellation_token();
        // N8 / M3: query real daemon facts (arch, os_type, kernel, host) from the runtime.
        let rt_status = self.app.engines().runtime.status(cancel.clone()).await;
        let daemon_facts = deploy_rules::daemon_facts_from_status(&rt_status);
        let target_arch = if daemon_facts.architecture.trim().is_empty() {
            host_arch_family()
        } else {
            daemon_facts.architecture.as_str()
        };

        let effective_image = if !custom_image.is_empty() {
            custom_image.clone()
        } else if opts.follow_tag {
            // R3-m8: an image update deploys the tag the pin names (Go FollowTag,
            // imageupdate.go:56-79).
            deploy_rules::follow_ref(&svc, target_arch).ok_or_else(|| {
                format!(
                    "{} names no tag to follow, so it has no image update",
                    svc.name
                )
            })?
        } else {
            image_for_arch(&svc.docker, target_arch)
        };
        if effective_image.trim().is_empty() {
            return Err(say("go.services.manual", &[("name", &svc.name)]).into());
        }
        let instances = opts
            .instances
            .or_else(|| existing.as_ref().map(|d| d.instances.max(1) as u32))
            .unwrap_or(1);
        // Go manager.go:537-539.
        if !(1..=MAX_INSTANCES).contains(&instances) {
            let max = MAX_INSTANCES.to_string();
            return Err(say("go.services.instancesRange", &[("max", &max)]).into());
        }

        // N9: enforce Go runsOnce backstop before touching any container (runtime.go:336-338).
        if instances > 1
            && (svc.docker.publishes_ports()
                || (!svc.docker.volumes.is_empty() && !svc.docker.per_copy_volumes()))
        {
            return Err(format!(
                "{} can only run one copy on this machine (publishes ports or uses shared volumes)",
                svc.name
            )
            .into());
        }

        // N1 / R3-4: settle the network before touching any container. With isolation on,
        // the fence is applied first and a fence that cannot be applied refuses the deploy
        // (Go runtime.go:456-474, networkForDeploy lanfence.go:1045-1072). A fence-gated
        // service holds the fence lock from this check through its start.
        let gated = svc.docker.fence_gated;
        let _fence_guard = if gated {
            Some(self.fence_lock.lock().await)
        } else {
            None
        };
        let fence = Arc::clone(&self.app.engines().lan_fence);
        let linux_daemon =
            daemon_facts.os_type.is_empty() || daemon_facts.os_type.eq_ignore_ascii_case("linux");
        let fence_id = if svc.docker.bridge_network() && linux_daemon {
            deploy_rules::network_for_deploy(fence.as_ref(), gated, cancel.clone()).await?
        } else {
            None
        };
        let fenced = fence_id.is_some().then_some(deploy_rules::FENCE_NETWORK);
        let fence_mode = fence.status(cancel.clone()).await.mode;
        let host_gpus = read_host_gpus(&daemon_facts);

        // Build and validate all specs BEFORE touching any running container.
        let mut spec = build_deploy_spec(
            &svc,
            &effective_image,
            &env,
            1,
            &opts,
            &host_gpus,
            fenced,
            &fence_mode,
            &daemon_facts.os_type,
        )?;
        spec.keys_in_file.clone_from(&keys_in_file);
        secretenv::values_for_file(slug, &keys_in_file, &spec.env)?;
        if let Some(hint) = &seed_hint {
            let hint_json =
                serde_json::to_string(hint).map_err(|e| format!("serialize seed hint: {e}"))?;
            spec.labels
                .insert(LABEL_SEED_FILE_HINT.to_owned(), hint_json);
            spec.labels
                .insert(LABEL_WALLET_MODE_HINT.to_owned(), opts.wallet_mode.clone());
            spec.env.extend(wallet_env);
        }
        let mut copy_specs = Vec::new();
        for inst in 2..=instances {
            let mut copy = build_deploy_spec(
                &svc,
                &effective_image,
                &env,
                inst,
                &opts,
                &host_gpus,
                fenced,
                &fence_mode,
                &daemon_facts.os_type,
            )?;
            copy.keys_in_file.clone_from(&keys_in_file);
            secretenv::values_for_file(slug, &keys_in_file, &copy.env)?;
            copy_specs.push(copy);
        }

        // Without it nobody could say what a deploy that fails has done.
        let runtime = &self.app.engines().runtime;
        let before = match runtime.inspect(slug, 1, cancel.clone()).await {
            Ok(c) => Some(c.container_id),
            Err(ContainerError::NotFound(_)) => None,
            Err(e) => return Err(e.to_string().into()),
        };
        if opts
            .ended
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            let why = match cancel.is_cancelled() {
                true => "go.runtime.lock.closing",
                false => "go.runtime.start.stopped",
            };
            return Err(say(why, &[]).into());
        }
        if left_proxy.is_some() {
            so_far.step = Step::LeavesProxy;
            let runtime = &self.app.engines().runtime;
            // An image that this deploy cannot use must not cost the copy that runs.
            runtime
                .prepare_image(&spec, cancel.clone())
                .await
                .map_err(|e| join(&e.to_string(), &say("go.runtime.route.kept", &[])))?;
            // S05: Remove routed/proxied copy first via a bound session before direct deploy.
            let session = runtime
                .open_session(cancel.clone())
                .await
                .map_err(|e| e.to_string())?;
            let removed = session.remove_all_proxied(held, slug, None, cancel.clone());
            if let Err(e) = removed.await {
                return Err(join(
                    &join(
                        &e.to_string(),
                        &say("go.runtime.route.halfDown", &[("name", slug)]),
                    ),
                    &say("go.runtime.route.hint", &[("name", slug)]),
                )
                .into());
            }
        }

        so_far.step = Step::First(before);
        // The engine asks this right before each start. It covers every copy of this deploy.
        let gate = StartGate {
            direct: self.app.as_ref(),
            leaving: left_proxy,
            fence_network: fence_id.as_ref().filter(|_| gated).map(|net| FenceNetwork {
                net,
                fence: fence.as_ref(),
            }),
            container: None,
        };
        let deployed = self
            .app
            .engines()
            .runtime
            .deploy(held, &spec, gate, &|_| {}, cancel.clone())
            .await;
        let primary = match deployed {
            Ok(primary) => primary,
            Err(e) => {
                self.show_warnings();
                let mut message = e.to_string();
                if left_proxy.is_some() {
                    message = self.left_route_and_failed(slug, &message).await;
                }
                return Err(Stopped {
                    undone: image_update_undone_detail(&e).map(str::to_owned),
                    message,
                });
            }
        };
        so_far.step = Step::Started;
        so_far.wallet.clone_from(&primary.wallet);
        self.note_wallet(slug, primary.wallet.as_ref());
        self.wanted_by_user(slug, 1);
        // Not before: a deploy that was refused leaves the copies above the new number as they are,
        // and a start of one of them that waits goes on.
        self.count_user_stop(slug, instances.saturating_add(1), u32::MAX);

        if let Some(proxy) = left_proxy {
            // Go manager.go:672-678: the primary runs from this machine's own IP now, as
            // the owner confirmed, so the route goes before the copies and the
            // scale-down, which can still fail.
            match lifecycle::clear_route(&self.app, slug, proxy) {
                Ok(true) => lifecycle::record_runtime_event(
                    &self.app,
                    slug,
                    "route_left",
                    &format!("proxy {proxy}"),
                ),
                Ok(false) => {}
                // With a route it may not run directly.
                Err(e) => {
                    lifecycle::record_runtime_event(&self.app, slug, "route_error", &e);
                    let now = match self
                        .stop_by_user(held, slug, 1, Some(&primary.container_id))
                        .await
                    {
                        Ok(()) => {
                            let _ = lifecycle::update_deployment_status(&self.app, slug, "exited");
                            say(
                                "go.runtime.route.stayedStopped",
                                &[("name", &svc.name), ("error", &e)],
                            )
                        }
                        Err(stop) => say(
                            "go.runtime.route.stayedRuns",
                            &[("name", &svc.name), ("error", &e), ("stop", &stop)],
                        ),
                    };
                    return Err(now.into());
                }
            }
        }

        // Copies that cannot be listed fail the deploy before its record is written, as Go
        // returns the `Copies` error (manager.go:614-617): a recorded lower count with a
        // copy still running would be undone by the next refresh.
        let _warnings = Warnings(self);
        let session = self
            .app
            .engines()
            .runtime
            .open_session(cancel.clone())
            .await
            .map_err(|e| e.to_string())?;
        let copies = session
            .copies(slug, cancel.clone())
            .await
            .map_err(|e| e.to_string())?;
        // Before the other copies start (Go manager.go:644-664): when one of them fails, the first one
        // runs all the same, and the window has to show it.
        let mut record = lifecycle::upsert_deployment(
            &self.app,
            slug,
            &primary.container_id,
            &primary.name,
            &primary.image,
            &primary.status,
            "docker",
            &custom_image,
            instances,
        )?;
        lifecycle::record_runtime_event(&self.app, slug, "deployed", &primary.image);

        if let Some(wallet) = primary.wallet.as_ref().filter(|w| !w.address.is_empty()) {
            // The address is public and only shown, so the deploy is done without it too.
            match lifecycle::set_wallet_address(&self.app, slug, &wallet.address) {
                Ok(()) => record.wallet_address.clone_from(&wallet.address),
                Err(e) => lifecycle::record_runtime_event(
                    &self.app,
                    slug,
                    "wallet_error",
                    &format!("the wallet address could not be recorded: {e}"),
                ),
            }
        }
        for (copy_spec, n) in copy_specs.iter().zip(2..) {
            self.app
                .engines()
                .runtime
                .deploy(held, copy_spec, gate, &|_| {}, cancel.clone())
                .await
                .inspect_err(|_| self.show_warnings())
                .map_err(|e| e.to_string())?;
            self.wanted_by_user(slug, n);
        }

        // M9 / M13: Scale down extra copies with their own per-copy volumes (Go manager.go:704).
        let stop_secs = svc.docker.stop_timeout_seconds();
        // A copy's own volume Docker kept when the copy went: the copy is gone, so the
        // scale-down goes on and the deploy answers with it at the end (Go
        // manager.go:696-716, app.go:1911-1914).
        let mut volumes_left: Vec<String> = Vec::new();
        for idx in copies {
            if idx > instances {
                let own_vols = svc.docker.own_copy_volumes(idx);
                let noted = self
                    .not_wanted_by_user(session.as_ref(), held, slug, idx)
                    .await
                    .map_err(|e| with_volumes_left(e, &volumes_left))?;
                volumes_left.extend(noted);
                match session
                    .remove_copy(held, slug, idx, stop_secs, &own_vols, None, cancel.clone())
                    .await
                {
                    Ok(()) => {}
                    Err(e) if is_volumes_left(&e) => volumes_left.push(e.to_string()),
                    Err(e) => return Err(with_volumes_left(e.to_string(), &volumes_left).into()),
                }
            }
        }

        let mut used = if values.is_empty() {
            saved_creds
        } else {
            values.clone()
        };
        used.extend(env);
        // Docker can repeat in these what it got.
        let clean = |text: &String| without_values(text, &so_far.secrets);
        let volumes_left = volumes_left.iter().map(clean).collect();
        Ok(Deployed {
            logins: self.save_logins(slug, so_far),
            wallet: primary.wallet,
            record,
            volumes_left,
            used: UsedLogins(used),
        })
    }

    /// What a deploy did with the wallet goes into the history, without the words (Go
    /// `afterWallet`, `services/wallet.go:96-112`). A seed that an earlier Desktop version stored
    /// is not deleted: that needs a rewrite of the whole database file, which nothing does yet.
    fn note_wallet(&self, slug: &str, wallet: Option<&WalletReport>) {
        let (event, detail) = match wallet {
            Some(w) if w.migrated => (
                "wallet_moved",
                "the wallet seed phrase moved into the node's data volume",
            ),
            Some(w) if w.generated => (
                "wallet_created",
                "a new wallet was created in the node's data volume",
            ),
            Some(w) if w.created => (
                "wallet_imported",
                "the pasted wallet seed phrase was written into the node's data volume",
            ),
            _ => return,
        };
        lifecycle::record_runtime_event(&self.app, slug, event, detail);
    }

    /// `why` ended a deploy that leaves a route, after the copy that ran through the proxy was
    /// taken down: what runs now, and what to do.
    async fn left_route_and_failed(&self, slug: &str, why: &str) -> String {
        let runtime = &self.app.engines().runtime;
        // The app may be closing, and the user has to know this all the same.
        let direct = runtime.inspect(slug, 1, CancellationToken::new()).await;
        let now = match direct {
            Ok(c) if ["running", "restarting", "paused"].contains(&c.status.as_str()) => {
                say("go.runtime.route.directRuns", &[])
            }
            Ok(_) | Err(ContainerError::NotFound(_)) => say("go.runtime.route.noneRuns", &[]),
            Err(_) => say("go.runtime.route.unknown", &[]),
        };
        let gone = say("go.runtime.route.takenDown", &[("name", slug)]);
        join(
            &join(why, &gone),
            &join(&now, &say("go.runtime.route.hint", &[("name", slug)])),
        )
    }

    fn resolve_deploy_service(&self, slug: &str) -> Result<ServiceRecord, String> {
        if is_custom_slug(slug) {
            let Some(def) = catalog_ops::get_custom_definition(&self.app, slug)? else {
                return Err(catalog_ops::unknown_custom(slug));
            };
            return Ok(custom_as_service(slug, &def, true));
        }
        self.get_service(slug)
    }

    fn stop_timeout_for(&self, slug: &str) -> u32 {
        self.catalog
            .get(slug)
            .map(|s| s.docker.stop_timeout_seconds())
            .unwrap_or(DEFAULT_STOP_TIMEOUT_SECS)
    }

    // --- S11–S15: Start / Stop / Restart (primary & copies) ---

    /// S11: Stop the primary container for `slug` using its catalog stop timeout (Storj 300s, default 30s).
    pub async fn stop_service(&self, slug: &str) -> Result<(), String> {
        self.app.ready()?;
        let (held, _guard) = self.lock_for_user(slug).await?;
        self.stop_by_user(&held, slug, 1, None).await?;
        let _ = lifecycle::update_deployment_status(&self.app, slug, "exited");
        lifecycle::record_runtime_event(&self.app, slug, "stopped", "");
        Ok(())
    }

    /// S12: Start the primary container for `slug` (enforcing route gate and LAN-fence gate).
    pub async fn start_service(&self, slug: &str) -> Result<(), String> {
        self.app.ready()?;
        let _guard = self.start_by_user(slug, 1, false).await?;
        let _ = lifecycle::update_deployment_status(&self.app, slug, "running");
        lifecycle::record_runtime_event(&self.app, slug, "started", "");
        Ok(())
    }

    /// S13: Restart the primary container for `slug` (enforcing route gate, LAN-fence gate, and stop timeout).
    pub async fn restart_service(&self, slug: &str) -> Result<(), String> {
        self.app.ready()?;
        let _guard = self.start_by_user(slug, 1, true).await?;
        let _ = lifecycle::update_deployment_status(&self.app, slug, "running");
        lifecycle::record_runtime_event(&self.app, slug, "restarted", "");
        Ok(())
    }

    /// Stop copy `instance` of `slug` for the user. The fence's guard starts a fence-gated
    /// container by itself, so the engine, which sees what the container is, tells it first,
    /// and tells it otherwise when the container still runs (Go `Stop`, `runtime.go:795-840`).
    /// `container`: the ID it must have.
    async fn stop_by_user(
        &self,
        held: &cashpilot_desktop_app::HeldSlug,
        slug: &str,
        instance: u32,
        container: Option<&str>,
    ) -> Result<(), String> {
        self.count_user_stop(slug, instance, instance);
        let engines = self.app.engines();
        let mark_stopped = |name: &str, stopped: bool| self.note_stopped(name, stopped);
        let container = container.filter(|id| !id.is_empty());
        let note = self.stop_note(slug, container, &mark_stopped);
        // Not the one of the app: Docker carries out a stop that was sent, so its end is waited for
        // and recorded. Each question to Docker has a limit, and the app waits when it closes.
        let cancel = CancellationToken::new();
        let timeout_secs = self.stop_timeout_for(slug);
        let done = engines
            .runtime
            .stop(held, slug, instance, timeout_secs, note, cancel)
            .await;
        self.show_warnings();
        done.map_err(|e| e.to_string())
    }

    fn stop_note<'a>(
        &self,
        slug: &str,
        container: Option<&'a str>,
        mark_stopped: &'a cashpilot_desktop_app::MarkStopped<'a>,
    ) -> StopNote<'a> {
        StopNote {
            gated: self.is_gated(slug, &BTreeMap::new()),
            mark_stopped,
            container,
        }
    }

    /// The user removes copy `instance` of `slug`, which follows. The whole request is counted
    /// before ([`Self::count_user_stop`]). What the user has to know when
    /// that is done.
    async fn not_wanted_by_user(
        &self,
        session: &dyn cashpilot_desktop_app::BoundContainerSession,
        held: &cashpilot_desktop_app::HeldSlug,
        slug: &str,
        instance: u32,
    ) -> Result<Option<String>, String> {
        let mark_stopped = |name: &str, stopped: bool| self.note_stopped(name, stopped);
        let note = self.stop_note(slug, None, &mark_stopped);
        let cancel = self.app.cancellation_token();
        let noted = session.not_wanted(held, slug, instance, note, cancel).await;
        noted.map_err(|e| e.to_string())
    }

    /// The user does not want the copies `from` to `to` of `slug` to run. Once for the whole
    /// request, after its checks and before it changes anything, so that a start which waits sees
    /// it whichever step fails.
    fn count_user_stop(&self, slug: &str, from: u32, to: u32) {
        let copies = (slug.to_owned(), from, to);
        *self.lock_user_stops().entry(copies).or_default() += 1;
    }

    /// How often the user did not want copy `instance` of `slug` to run.
    fn user_stops_of(&self, slug: &str, instance: u32) -> u64 {
        let stops = self.lock_user_stops();
        let of_it = stops.iter().filter(|((service, from, to), _)| {
            service == slug && (*from..=*to).contains(&instance)
        });
        of_it.map(|(_, times)| times).sum()
    }

    fn lock_user_stops(&self) -> std::sync::MutexGuard<'_, BTreeMap<(String, u32, u32), u64>> {
        self.user_stops
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_still_noted(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, String>> {
        self.still_noted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Tell the fence whether the container `name` is stopped on purpose. This is the newest
    /// wish, so nothing is left to do for an earlier one. A stop counts from here on also when it
    /// could not be saved.
    fn note_stopped(&self, name: &str, stopped: bool) -> Result<bool, String> {
        let told = self.app.engines().lan_fence.mark_stopped(name, stopped);
        if stopped || told.is_ok() {
            self.lock_still_noted().remove(name);
        }
        told.map_err(|e| e.to_string())
    }

    /// Remove the notes of earlier stops that [`Self::wanted_by_user`] could not. Under the lock
    /// of the service, so that a stop since then counts.
    fn clear_still_noted(&self) {
        let left = self.lock_still_noted().clone();
        for (name, slug) in left {
            let Ok((_held, _guard)) = self.locker.try_lock(&slug) else {
                continue;
            };
            let still = self.lock_still_noted().contains_key(&name);
            // One that fails again stays for the next pass.
            if still && self.app.engines().lan_fence.clear_again(&name).is_ok() {
                self.lock_still_noted().remove(&name);
            }
        }
    }

    /// The user wants this container to run, so an earlier stop of it no longer counts. A
    /// note that cannot be cleared only keeps a crashed one down until it is.
    fn wanted_by_user(&self, slug: &str, instance: u32) {
        let name = container_name(slug, instance);
        if let Err(e) = self.note_stopped(&name, false) {
            self.emit_error(
                "containers",
                &say(
                    "go.runtime.recover.startNoteStays",
                    &[("name", &name), ("error", &e)],
                ),
            );
            self.lock_still_noted().insert(name, slug.to_owned());
        }
        self.show_warnings();
    }

    /// Show what the runtime could not do after a step that is done.
    fn show_warnings(&self) {
        for warning in self.app.engines().runtime.take_warnings() {
            self.emit_error("containers", &warning);
        }
    }

    /// Bring every direct container in line with what may run from this computer's own IP
    /// now. Where that is refused, Docker stops starting it by itself and it is stopped; where
    /// it is allowed again, Docker may, and nothing is started. A second call waits, so the
    /// last one goes by the newest setting and says what is left, which the bell shows.
    pub async fn hold_direct(&self) -> Vec<String> {
        let runtime = Arc::clone(&self.app.engines().runtime);
        self.hold_direct_on(runtime.as_ref()).await.left
    }

    /// [`Self::hold_direct`] on `runtime`, which can be one that answers for a single engine only.
    pub async fn hold_direct_on(&self, runtime: &dyn ContainerRuntime) -> Held {
        let _pass = self.hold_lock.lock().await;
        self.clear_still_noted();
        let held = self.hold_direct_pass(runtime).await;
        self.show_warnings();
        let _ = self.app.set_unsettled(held.left.clone());
        held
    }

    /// The restart policies of all services first, then the stops, at most four services at a
    /// time: a slow one holds up only the stops behind it.
    async fn hold_direct_pass(&self, runtime: &dyn ContainerRuntime) -> Held {
        // One that cannot be read counts as one that may refuse.
        let any = !matches!(self.app.proxied_only(), Ok(false));
        let routed = self.app.routed_services();
        let all = any || !matches!(&routed, Ok(slugs) if slugs.is_empty());
        let cancel = self.app.cancellation_token();
        let found = match runtime.direct_slugs(all, cancel.clone()).await {
            Ok(found) => found,
            Err(e) => {
                return Held {
                    left: vec![format!("Docker ({e})")],
                    listed: false,
                };
            }
        };
        let left = std::sync::Mutex::new(found.left);
        let mut up = Vec::new();
        for (slug, marked) in found.slugs {
            if !any && !marked && matches!(&routed, Ok(slugs) if !slugs.contains(&slug)) {
                continue;
            }
            // The next start of the app goes on with it.
            if cancel.is_cancelled() {
                left.lock().unwrap_or_else(|e| e.into_inner()).push(slug);
                continue;
            }
            if (self.hold_step(runtime, &slug, HoldStep::Policy, &left)).await {
                up.push(slug);
            }
        }
        let up = std::sync::Mutex::new(up.into_iter());
        let next = || up.lock().ok()?.next();
        let stops = async || {
            while let Some(slug) = next() {
                if cancel.is_cancelled() {
                    left.lock().unwrap_or_else(|e| e.into_inner()).push(slug);
                    continue;
                }
                self.hold_step(runtime, &slug, HoldStep::Stop, &left).await;
            }
        };
        tokio::join!(stops(), stops(), stops(), stops());
        Held {
            left: left.into_inner().unwrap_or_default(),
            listed: true,
        }
    }

    /// One step of a pass for `slug`, under its lock: a pass that waited goes by the newest
    /// setting, and copies of one service stop one after the other. What it cannot settle goes
    /// into `left`. Answers whether something has to be stopped.
    async fn hold_step(
        &self,
        runtime: &dyn ContainerRuntime,
        slug: &str,
        step: HoldStep,
        left: &std::sync::Mutex<Vec<String>>,
    ) -> bool {
        let mark_stopped = |name: &str, stopped: bool| self.note_stopped(name, stopped);
        // Until what was done is recorded, or an older "stopped" could follow a newer start.
        let lock = self.locker.try_lock(slug);
        let done = match &lock {
            Ok((held, _guard)) => {
                let hold = DirectHold {
                    direct: self.app.as_ref(),
                    gated: self.is_gated(slug, &BTreeMap::new()),
                    stop_timeout_secs: self.stop_timeout_for(slug),
                    mark_stopped: &mark_stopped,
                    step,
                };
                let room = OWN_ROOM + Duration::from_secs(u64::from(hold.stop_timeout_secs));
                // Not the one of the app: Docker carries out a stop that was sent, so its end is
                // waited for and recorded. The app waits for that when it closes.
                let cancel = CancellationToken::new();
                let done = runtime.settle_direct(held, slug, hold, cancel.clone());
                tokio::pin!(done);
                // The lock stays held until the work has ended, so it is told to end, never dropped.
                match tokio::time::timeout(room, &mut done).await {
                    Ok(done) => done,
                    Err(_) => {
                        cancel.cancel();
                        // Its time is over. The app does not close.
                        let why = || format!("it took longer than {} seconds", room.as_secs());
                        done.await.map_err(|e| match e {
                            ContainerError::Cancelled => ContainerError::Timeout(why()),
                            e => e,
                        })
                    }
                }
            }
            Err(e) => Err(e.clone()),
        };
        let done = done.unwrap_or_else(|e| DirectSettled {
            left: vec![format!("{slug} ({e})")],
            ..DirectSettled::default()
        });
        for (instance, why) in done.stopped {
            #[cfg(test)]
            if let Some(hook) = self.before_hold_record.lock().unwrap().as_ref() {
                hook();
            }
            if instance == 1 {
                let _ = lifecycle::update_deployment_status(&self.app, slug, "stopped");
            }
            let why = self.without_secrets(slug, &why);
            lifecycle::record_runtime_event(&self.app, slug, "stopped", &why);
        }
        if let Ok(mut left) = left.lock() {
            for one in done.left {
                if !left.contains(&one) {
                    left.push(one);
                }
            }
        }
        done.up
    }

    /// Start (or, with `restart`, restart) copy `instance` of `slug` for the user. Returns the
    /// hold on the service.
    ///
    /// The filtered network can have been made again since a fence-gated container stopped.
    /// The fence attaches such a container again, but never one of a service that is held. So a
    /// start that is refused for its network lets go of the service, has the fence check once,
    /// and tries once more: the same container, and not when the user stopped it meanwhile. That
    /// check can start it too, and then it is done.
    async fn start_by_user(
        &self,
        slug: &str,
        instance: u32,
        restart: bool,
    ) -> Result<Alone, String> {
        let name = container_name(slug, instance);
        let stops = || self.user_stops_of(slug, instance);
        // The container of the first try, and how often the user had stopped it by then.
        let mut first: Option<(FirstTry, u64)> = None;
        // The last deploy did not finish, and it was undone: what became of the container that it
        // was to replace.
        let mut undone: Option<Back> = None;
        let _warnings = Warnings(self);
        // The app waits for the whole of it when it closes, also while the fence checks.
        let _work = self.app.running().begin()?;
        loop {
            let (held, guard) = self.lock_for_user(slug).await?;
            if first.as_ref().is_some_and(|(_, then)| *then != stops()) {
                return Err(say(
                    "go.runtime.recover.notStarted",
                    &[
                        ("name", &name),
                        ("why", &say("go.runtime.start.stopped", &[])),
                    ],
                ));
            }
            lifecycle::check_direct_allowed(&self.app, slug, None).map_err(|e| e.message)?;
            // Before a deploy is settled: one that came since the first try is not for this request.
            if let Some((seen, _)) = &first {
                let same = self.look_before_start(slug, instance, Some(seen)).await;
                same.map_err(|why| match &undone {
                    None => why,
                    Some(back) => is_back(&name, back, &why),
                })?;
            }
            if let Some(back) = self.settle_before_start(&held, slug, instance).await? {
                let started = back == Back::Started;
                // The guard leaves one alone that the user stopped before.
                if started || back == Back::Guard {
                    self.wanted_by_user(slug, instance);
                }
                undone = Some(back);
                if started {
                    self.emit_error("containers", &runs_again(&name));
                    return Ok(guard);
                }
            }
            let not_started = |why: String| match &undone {
                None => why,
                Some(back) => is_back(&name, back, &why),
            };
            let want = first.as_ref().map(|(seen, _)| seen);
            let restart = restart.then(|| self.stop_timeout_for(slug));
            match self
                .start_guarded(&held, slug, instance, restart, want)
                .await
                .map_err(not_started)?
            {
                Ok(()) => {
                    self.wanted_by_user(slug, instance);
                    if undone.is_some() {
                        self.emit_error("containers", &runs_again(&name));
                    }
                    return Ok(guard);
                }
                Err((_, why)) if first.is_some() => {
                    return Err(not_started(say(
                        "go.runtime.recover.notStarted",
                        &[("name", &name), ("why", &why)],
                    )));
                }
                Err((seen, _)) => first = Some((seen, stops())),
            }
            drop((held, guard));
            let _fence_guard = self.fence_lock.lock().await;
            let fence = Arc::clone(&self.app.engines().lan_fence);
            // What it could not do shows in the next try.
            let _ = fence.reconcile(self.app.cancellation_token()).await;
        }
    }

    /// Settle the last deploy of copy `instance` of `slug`, which the user starts. See
    /// [`cashpilot_desktop_app::ContainerRuntime::settle_before_start`].
    async fn settle_before_start(
        &self,
        held: &cashpilot_desktop_app::HeldSlug,
        slug: &str,
        instance: u32,
    ) -> Result<Option<Back>, String> {
        // The start that follows goes through the fence, so here it is not needed.
        let gate = StartGate {
            direct: self.app.as_ref(),
            leaving: None,
            fence_network: None,
            container: None,
        };
        let gated = self.is_gated(slug, &BTreeMap::new());
        let runtime = &self.app.engines().runtime;
        let cancel = self.app.cancellation_token();
        let done = runtime.settle_before_start(held, slug, instance, gate, gated, cancel);
        done.await.map_err(|e| e.to_string())
    }

    /// The container of copy `instance` of `slug`, which has to be of that service, and the one
    /// that an earlier try for the same wish saw.
    async fn look_before_start(
        &self,
        slug: &str,
        instance: u32,
        first: Option<&FirstTry>,
    ) -> Result<cashpilot_desktop_app::ContainerDetails, String> {
        let name = container_name(slug, instance);
        let runtime = &self.app.engines().runtime;
        let cancel = self.app.cancellation_token();
        let got = runtime.inspect(slug, instance, cancel).await;
        let got = got.map_err(|e| check_failed(&name, &e))?;
        let service = got.labels.get(LABEL_SERVICE).filter(|s| !s.is_empty());
        if service.is_some_and(|s| s != slug) || first.is_some_and(|c| c.id != got.container_id) {
            return Err(say("go.runtime.recover.replaced", &[("name", &name)]));
        }
        Ok(got)
    }

    /// Start (or, with `restart`, restart) copy `instance` of `slug`. A fence-gated container
    /// (by its label or the catalog) starts only behind an applied fence and only when it
    /// sits on the fenced network alone, with the fence lock held from the check to the
    /// start; one that cannot be inspected is refused (Go `startGuarded` and
    /// `gatedStartProblem`, `runtime.go:855-916`, `onlyOnFence` `:918-940`, `isGated`
    /// `lanfence.go:1164-1171`). `first`: what an earlier try for the same wish saw.
    /// It must still have that ID, and if it was started since, nothing is left to do. The inner
    /// error is of a fence-gated container that Docker could not start on its network, and why.
    async fn start_guarded(
        &self,
        held: &cashpilot_desktop_app::HeldSlug,
        slug: &str,
        instance: u32,
        restart: Option<u32>,
        first: Option<&FirstTry>,
    ) -> Result<Result<(), (FirstTry, String)>, String> {
        let cancel = self.app.cancellation_token();
        let runtime = Arc::clone(&self.app.engines().runtime);
        let name = container_name(slug, instance);
        let got = self.look_before_start(slug, instance, first).await?;
        let want = first.map(|seen| seen.id.as_str());
        if let Some(seen) = first {
            // Without both of its starts, nothing says whether the wish is already done.
            if seen.started_at.is_empty() || got.started_at.is_empty() {
                return Err(say(
                    "go.runtime.recover.notStarted",
                    &[
                        ("name", &name),
                        ("why", &say("go.runtime.start.noTime", &[])),
                    ],
                ));
            }
            if seen.started_at != got.started_at {
                return match got.status.as_str() {
                    "running" | "restarting" | "paused" => Ok(Ok(())),
                    _ => Err(say("go.runtime.start.ended", &[("name", &name)])),
                };
            }
        }
        let want = want.unwrap_or(&got.container_id);
        let fence = Arc::clone(&self.app.engines().lan_fence);
        let mut fence_id = None;
        let _fence_guard = if self.is_gated(slug, &got.labels) {
            let guard = self.fence_lock.lock().await;
            let again = runtime
                .inspect(slug, instance, cancel.clone())
                .await
                .map_err(|e| check_failed(&name, &e))?;
            if self.is_gated(slug, &again.labels) {
                let net = deploy_rules::network_for_start(fence.as_ref(), &name, cancel.clone());
                fence_id = Some(net.await?);
                if let Some(problem) = only_on_fence(
                    again
                        .labels
                        .get(LABEL_NETWORK_MODE_HINT)
                        .map(String::as_str),
                    &again.networks,
                ) {
                    // Go go.runtime.fence.gatedOffFence.
                    return Err(say(
                        "go.runtime.fence.gatedOffFence",
                        &[("name", &name), ("problem", &problem)],
                    ));
                }
            }
            Some(guard)
        } else {
            None
        };
        let gate = StartGate {
            direct: self.app.as_ref(),
            leaving: None,
            fence_network: fence_id.as_ref().map(|net| FenceNetwork {
                net,
                fence: fence.as_ref(),
            }),
            container: Some(want).filter(|id| !id.is_empty()),
        };
        let started = match restart {
            None => runtime.start(held, slug, instance, gate, cancel).await,
            Some(timeout) => {
                runtime
                    .restart(held, slug, instance, gate, timeout, cancel)
                    .await
            }
        };
        match started {
            Ok(()) => Ok(Ok(())),
            Err(ContainerError::Refused(e)) if e.code == NOT_ON_NETWORK && fence_id.is_some() => {
                let seen = FirstTry {
                    id: want.to_owned(),
                    started_at: got.started_at.clone(),
                };
                Ok(Err((seen, e.message)))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Go `fence.isGated`: labelled so at deploy, or a service the catalog marks
    /// `fence_gated`, which covers containers made before the label. The service is the one
    /// that was asked for, whatever holds its name now.
    fn is_gated(&self, slug: &str, labels: &BTreeMap<String, String>) -> bool {
        if labels.get(LABEL_FENCE_GATED).map(String::as_str) == Some("true") {
            return true;
        }
        self.catalog.get(slug).is_some_and(|s| s.docker.fence_gated)
    }

    /// S14: Stop numbered copy `n` (`n >= 2`) of `slug`.
    pub async fn stop_service_copy(&self, slug: &str, n: u32) -> Result<(), String> {
        if n < 2 {
            return Err("copy index must be 2 or greater".to_owned());
        }
        self.app.ready()?;
        let (held, _guard) = self.lock_for_user(slug).await?;
        self.stop_by_user(&held, slug, n, None).await?;
        self.lock_measured().copies.clear();
        lifecycle::record_runtime_event(&self.app, slug, "copy_stopped", &format!("copy {n}"));
        Ok(())
    }

    /// S15: Start numbered copy `n` (`n >= 2`) of `slug`.
    pub async fn start_service_copy(&self, slug: &str, n: u32) -> Result<(), String> {
        if n < 2 {
            return Err("copy index must be 2 or greater".to_owned());
        }
        self.app.ready()?;
        let _guard = self.start_by_user(slug, n, false).await?;
        self.lock_measured().copies.clear();
        lifecycle::record_runtime_event(&self.app, slug, "copy_started", &format!("copy {n}"));
        Ok(())
    }

    // --- S16 / S17: Removal ---

    /// S16: What removing `slug` would take, on every container it has. An error when it has none,
    /// or when that cannot be told: the user is then only asked for a removal that keeps the data.
    pub async fn plan_service_removal(&self, slug: &str) -> Result<RemovalPlan, String> {
        self.app.ready()?;
        let critical = self.critical_volumes_for(slug);
        let runtime = &self.app.engines().runtime;
        let cancel = self.app.cancellation_token();
        let plan = runtime.plan_removal(slug, critical.as_ref(), cancel).await;
        let plan = self.settle_plan(plan.map_err(|e| e.to_string())?)?;
        if plan.taken.is_empty() {
            return Err(format!("{slug} has no container"));
        }
        Ok(plan)
    }

    /// What only the catalog and the store know: the volumes of each copy, and a route.
    fn settle_plan(&self, mut plan: RemovalPlan) -> Result<RemovalPlan, String> {
        let route = self.app.route_of(&plan.slug).map_err(|e| e.to_string())?;
        // Before the rest: what the user confirms has it too.
        plan.routed = route.is_some();
        let service = self.catalog.get(&plan.slug);
        Ok(plan.settle(&|n| {
            let service = service.as_ref();
            service
                .map(|s| s.docker.own_copy_volumes(n))
                .unwrap_or_default()
        }))
    }

    /// S17: Remove `slug`: the copies through a proxy, copies 2..N, then the service itself, all
    /// on one connection to one engine and under the service's lock (Go
    /// `RemoveConfirmedWithReport`, `manager.go:985-1290`).
    ///
    /// The plan is read again first. When it is not the one that the user confirmed, or Docker
    /// does not say, nothing is changed. A volume is deleted only when that plan names it.
    pub async fn remove_service_report(
        &self,
        slug: &str,
        asked: &RemovalRequest,
    ) -> Result<RemovalResult, String> {
        self.app.ready()?;
        let (held, _guard) = self.lock_for_user(slug).await?;
        let done = self.remove_held(&held, slug, asked).await;
        if let Err(e) = &done {
            let e = self.without_secrets(slug, e);
            lifecycle::record_runtime_event(&self.app, slug, "remove_error", &e);
        }
        done
    }

    async fn remove_held(
        &self,
        held: &cashpilot_desktop_app::HeldSlug,
        slug: &str,
        asked: &RemovalRequest,
    ) -> Result<RemovalResult, String> {
        let changed = || say("go.services.removalChanged", &[]);
        // Nobody named the data. Go deletes it all the same; its window never asks for that.
        if asked.delete_data && asked.confirmed.is_empty() {
            return Err(changed());
        }
        let cancel = self.app.cancellation_token();
        let critical = self.critical_volumes_for(slug);
        let _warnings = Warnings(self);
        let read = async {
            let runtime = &self.app.engines().runtime;
            let session = runtime.open_session(cancel.clone()).await;
            let session = session.map_err(|e| e.to_string())?;
            let plan = session.plan_removal(slug, critical.as_ref(), cancel.clone());
            let plan = plan.await.map_err(|e| e.to_string())?;
            Ok::<_, String>((session, self.settle_plan(plan)?))
        };
        let read = read.await;
        if let Ok((_, plan)) = &read {
            if !asked.confirmed.is_empty() && plan.fingerprint != asked.confirmed {
                return Err(changed());
            }
            if asked.delete_data && !asked.allow_critical && plan.has_critical() {
                return Err(plan.critical_refusal());
            }
        }
        self.count_user_stop(slug, 1, u32::MAX);
        let (session, plan) = read?;

        let stop_secs = self.stop_timeout_for(slug);
        let mut opts = RemoveOptions::default();
        // The data of a service with a route stays, and nobody was asked about it.
        opts.delete_data = asked.delete_data && !plan.routed;
        opts.critical = critical;
        opts.allow_critical = asked.allow_critical;
        opts.stop_timeout_secs = Some(stop_secs);

        let copies = session.copies(slug, cancel.clone()).await;
        let copies = copies.map_err(|e| e.to_string())?;
        // A copy that the plan does not have is a new one, or only a note is left of it.
        if copies
            .iter()
            .any(|n| plan.taken.iter().all(|c| c.instance != *n))
        {
            let critical = self.critical_volumes_for(slug);
            let now = session.plan_removal(slug, critical.as_ref(), cancel.clone());
            let now = self.settle_plan(now.await.map_err(|e| e.to_string())?)?;
            if now.fingerprint != plan.fingerprint {
                return Err(changed());
            }
        }
        session
            .remove_all_proxied(held, slug, Some(&plan), cancel.clone())
            .await
            .map_err(|e| e.to_string())?;
        let svc_opt = self.catalog.get(slug);
        let mut volumes_left: Vec<String> = Vec::new();
        let mut data_left = false;
        // All of them before the first removal. When one fails, the guard of the fence starts none
        // of those that are left.
        for idx in copies.iter().copied().chain([1]) {
            let noted = self
                .not_wanted_by_user(session.as_ref(), held, slug, idx)
                .await
                .map_err(|e| with_volumes_left(e, &volumes_left))?;
            volumes_left.extend(noted);
        }
        for idx in copies {
            // M9: pass OwnCopyVolumes(idx) when delete_data is true (Go manager.go:1062, 1131-1150).
            let copy_vols: Vec<String> = match &svc_opt {
                Some(s) if opts.delete_data => {
                    plan.volumes_of_copy(idx, s.docker.own_copy_volumes(idx))
                }
                _ => Vec::new(),
            };
            // The copy is gone and the removal goes on; the volume left on disk is
            // reported at the end (Go manager.go:1060-1073).
            match session
                .remove_copy(
                    held,
                    slug,
                    idx,
                    stop_secs,
                    &copy_vols,
                    Some(&plan),
                    cancel.clone(),
                )
                .await
            {
                Ok(()) => {}
                Err(e) if is_volumes_left(&e) => {
                    data_left = true;
                    volumes_left.push(e.to_string());
                }
                Err(e) => return Err(with_volumes_left(e.to_string(), &volumes_left)),
            }
        }
        let deleted = opts.delete_data;
        let mut gone = plan.container_id.is_empty();
        match session.remove(held, &plan, 1, opts, cancel.clone()).await {
            Ok(()) => {}
            // The container is gone, so the row goes too.
            Err(ContainerError::VolumesLeft(names)) => {
                volumes_left.extend(names.iter().map(|volume| {
                    say(
                        "go.runtime.deploy.volumeDeleteFailed",
                        &[("volume", volume)],
                    )
                }));
                data_left = true;
            }
            // Somebody else removed it meanwhile.
            Err(ContainerError::NotFound(_)) => gone = true,
            Err(e) => return Err(with_volumes_left(e.to_string(), &volumes_left)),
        }
        let detail = removed_detail(&plan, gone, deleted, data_left);

        lifecycle::delete_deployment_record(&self.app, slug)
            .map_err(|e| with_volumes_left(e, &volumes_left))?;
        lifecycle::record_runtime_event(&self.app, slug, "removed", detail);
        self.app.emit_changed();
        if !volumes_left.is_empty() {
            return Err(volumes_left.join("\n"));
        }
        let names = asked.check_volumes.as_deref().unwrap_or_default();
        let mut report = session.removal_report(names, cancel).await;
        report.checked &= asked.check_volumes.is_some();
        Ok(report)
    }

    /// [`Self::remove_service_report`] for a user who confirms what the plan names now.
    #[cfg(test)]
    async fn remove_service(
        &self,
        slug: &str,
        delete_data: bool,
        allow_critical: bool,
    ) -> Result<(), String> {
        let plan = self.plan_service_removal(slug).await;
        let asked = RemovalRequest {
            delete_data,
            allow_critical,
            confirmed: plan.map_or("not read".to_owned(), |p| p.fingerprint),
            check_volumes: None,
        };
        self.remove_service_report(slug, &asked).await.map(drop)
    }

    /// Parse `docker.critical_volumes` from the catalog entry (C1).
    ///
    /// In the real catalog YAML (e.g. `services/bandwidth/mysterium.yml:99-103`,
    /// Go `internal/catalog/catalog.go` `CriticalVolume { Target, Holds }`),
    /// `critical_volumes` is a list of `{ target, holds }` objects.
    fn critical_volumes_for(&self, slug: &str) -> Option<BTreeMap<String, String>> {
        let svc = self.catalog.get(slug)?;
        let mut map = BTreeMap::new();
        if let Some(arr) = svc.raw["docker"]["critical_volumes"].as_array() {
            for item in arr {
                let target = item["target"].as_str().unwrap_or("").trim();
                if target.is_empty() {
                    continue;
                }
                let holds = item["holds"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Irreplaceable service data");
                map.insert(target.to_owned(), holds.to_owned());
            }
        } else if let Some(obj) = svc.raw["docker"]["critical_volumes"].as_object() {
            for (path, desc) in obj {
                map.insert(
                    path.clone(),
                    desc.as_str()
                        .unwrap_or("Irreplaceable service data")
                        .to_owned(),
                );
            }
        }
        Some(map)
    }

    // --- S18 / S19: Logs ---

    /// S18: Fetch logs for the primary container of `slug`.
    pub async fn get_logs(&self, slug: &str, lines: usize) -> Result<String, String> {
        self.logs_of(slug, 1, lines).await
    }

    /// S19: Fetch logs for numbered copy `n` (`n >= 2`) of `slug`.
    pub async fn get_copy_logs(&self, slug: &str, n: u32, lines: usize) -> Result<String, String> {
        if n < 2 {
            return Err("copy index must be 2 or greater".to_owned());
        }
        self.logs_of(slug, n, lines).await
    }

    /// The log of one container, or why there is none, without the logins of the service. A
    /// container can write its own login there, and the window shows a saved one only when asked.
    async fn logs_of(&self, slug: &str, n: u32, lines: usize) -> Result<String, String> {
        self.app.ready()?;
        let cancel = self.app.cancellation_token();
        let read = self.app.engines().runtime.logs(slug, n, lines, cancel);
        let read = async { read.await.map_err(|e| e.to_string()) };
        self.clean_log(slug, read).await
    }

    /// What `read` gives, the log of `slug` or why there is none, without the logins of the
    /// service. An error, and nothing is read, when those cannot be read.
    pub async fn clean_log(
        &self,
        slug: &str,
        read: impl Future<Output = Result<String, String>>,
    ) -> Result<String, String> {
        let before = self.secrets_in_logs(slug)?;
        let read = read.await;
        // The user can save another login meanwhile. What runs still writes the one before.
        let mut secrets = self.secrets_in_logs(slug)?;
        secrets.extend(before);
        let clean = |text: &str| self.app.without_hidden(&without_values(text, &secrets));
        read.map(|text| clean(&text)).map_err(|e| clean(&e))
    }

    /// What no log of `slug` may show now. An error when its saved logins cannot be read: then
    /// nobody can find them in a text.
    fn secrets_in_logs(&self, slug: &str) -> Result<BTreeSet<String>, String> {
        let saved = match self.app.get_credentials(slug) {
            Ok(saved) => saved,
            Err(e) => {
                let slugs = self.app.with_store(list_credential_slugs);
                let none = matches!(slugs, Ok(Ok(slugs)) if !slugs.iter().any(|s| s == slug));
                if !none {
                    return Err(format!("read saved credentials for {slug}: {e}"));
                }
                BTreeMap::new()
            }
        };
        let svc = self.resolve_deploy_service(slug).ok();
        Ok(secrets_of(svc.as_ref(), &saved))
    }

    /// The command line of this Docker, `docker` or `podman`. Empty when it does not say.
    pub async fn container_cli(&self) -> String {
        let cancel = self.app.cancellation_token();
        let runtime = &self.app.engines().runtime;
        match runtime.open_session(cancel.clone()).await {
            Ok(session) => session.removal_report(&[], cancel).await.cli,
            Err(_) => String::new(),
        }
    }

    // --- S20: RefreshDeployments ---

    /// S20: Reconcile live container states from `ContainerRuntime::list` into SQLite `deployments`.
    ///
    /// It writes a service only under that service's lock, tried without waiting, so a
    /// removal or deploy that holds the lock is never overwritten by an older read; a busy
    /// service keeps its row and the next refresh records it (Go manager.go:1320-1456).
    ///
    /// It holds many services at once, so it ends after [`REFRESH_LIMIT`], and then each row
    /// stays as it is. That limit is for Docker and the database together. What the services use
    /// is read after that, when none is held any more: it takes a second or two, and without it
    /// the rows are as good.
    pub async fn refresh_deployments(&self) -> Result<Vec<DeploymentRecord>, String> {
        self.app.ready()?;
        let until = tokio::time::Instant::now() + REFRESH_LIMIT;
        let mut rows = tokio::time::timeout_at(until, self.refresh_held(until))
            .await
            .map_err(|_| "Docker did not list the containers in time".to_owned())??;
        self.measure(&rows).await;
        self.app.fill_usage(&mut rows);
        Ok(rows)
    }

    /// Read what the containers of `rows`, and the other copies, use now (Go
    /// `statsForContainers`). What cannot be read is not known.
    async fn measure(&self, rows: &[DeploymentRecord]) {
        let mut rows: Vec<_> = rows.iter().filter(|row| !is_program(row)).collect();
        if !(rows.iter()).any(|row| row.status == "running" || row.instances > 1) {
            return;
        }
        rows.retain(|row| row.status == "running");
        let number = {
            let mut measured = self.lock_measured();
            measured.begun += 1;
            measured.begun
        };
        // It ends when the app closes, whatever Docker does.
        let cancel = self.app.cancellation_token();
        let read = self.app.engines().runtime.stats(cancel);
        let read = tokio::time::timeout(USAGE_LIMIT, read).await;
        let read = read.ok().and_then(Result::ok).unwrap_or_default();
        // Held to the end, so a newer read cannot come between. Whoever has a service can wait for
        // this lock, and the services below are only tried, so neither waits for the other.
        let mut measured = self.lock_measured();
        if number < measured.of {
            return;
        }
        measured.of = number;
        measured.copies = (read.iter().filter(|c| c.instance > 1))
            .map(|c| (c.container_id.clone(), usage_of(c)))
            .collect();
        for row in rows {
            // Somebody changes it, or did: the figures can be of the time before.
            let Ok((_held, _guard)) = self.locker.try_lock(&row.slug) else {
                continue;
            };
            let now = lifecycle::get_deployment(&self.app, &row.slug);
            if !matches!(&now, Ok(Some(now)) if now.status == "running"
                && now.container_id == row.container_id)
            {
                continue;
            }
            // The row can be of a later copy, when the first one is gone. That one has its own.
            let of_it =
                (read.iter()).find(|c| c.instance <= 1 && c.container_id == row.container_id);
            let (cpu, memory) = of_it.map(usage_of).unwrap_or_default();
            self.app.note_usage(&row.slug, cpu, memory);
        }
    }

    /// What copy 2 or up in the container `id` used at the last look.
    pub fn usage_of_copy(&self, id: &str) -> (Option<f64>, Option<f64>) {
        let measured = self.lock_measured();
        measured.copies.get(id).copied().unwrap_or_default()
    }

    fn lock_measured(&self) -> std::sync::MutexGuard<'_, Measured> {
        self.measured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn refresh_held(
        &self,
        until: tokio::time::Instant,
    ) -> Result<Vec<DeploymentRecord>, String> {
        let mut guards: BTreeMap<String, cashpilot_desktop_app::SlugReleaseGuard> = BTreeMap::new();
        let mut busy: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut hold = |slug: &str| -> bool {
            if slug.is_empty() || guards.contains_key(slug) || busy.contains(slug) {
                return false;
            }
            match self.locker.try_lock(slug) {
                Ok((_held, guard)) => {
                    guards.insert(slug.to_owned(), guard);
                    true
                }
                Err(_) => {
                    busy.insert(slug.to_owned());
                    false
                }
            }
        };
        // Go manager.go:1351-1353: the services with a row, before the read.
        for dep in lifecycle::list_deployments(&self.app)? {
            hold(&dep.slug);
        }
        let mut live = self
            .app
            .engines()
            .runtime
            .list(self.app.cancellation_token())
            .await
            .map_err(|e| e.to_string())?;
        // Go manager.go:1372-1385: a service first seen in this read is locked, then the
        // runtime is read again so its row too comes from a read under its lock.
        let mut again = false;
        for c in &live {
            again |= hold(&c.slug);
        }
        if again {
            live = self
                .app
                .engines()
                .runtime
                .list(self.app.cancellation_token())
                .await
                .map_err(|e| e.to_string())?;
        }

        let mut by_slug: BTreeMap<String, (cashpilot_desktop_app::ContainerInfo, u32)> =
            BTreeMap::new();
        for c in live {
            by_slug
                .entry(c.slug.clone())
                .and_modify(|(primary, max_inst)| {
                    *max_inst = (*max_inst).max(c.instance);
                    if c.instance == 1 {
                        *primary = c.clone();
                    }
                })
                .or_insert((c.clone(), c.instance.max(1)));
        }

        let existing = lifecycle::list_deployments(&self.app)?;
        // Docker knows nothing about a program. Whoever looks after those writes their rows.
        for dep in existing.iter().filter(|d| is_program(d)) {
            guards.remove(&dep.slug);
        }
        // Go manager.go:1416-1424: only a service whose lock this refresh holds.
        let gone = existing.iter().map(|dep| &dep.slug);
        let gone = gone.filter(|s| guards.contains_key(*s) && !by_slug.contains_key(*s));
        let missing: Vec<String> = gone.cloned().collect();
        by_slug.retain(|slug, _| guards.contains_key(slug));
        let mut rows = Vec::new();
        for (slug, (primary, instances)) in by_slug {
            let custom_img = existing
                .iter()
                .find(|d| d.slug == slug)
                .map(|d| d.custom_image.clone())
                .unwrap_or_default();
            rows.push(lifecycle::LiveRow {
                slug,
                container_id: primary.container_id,
                name: primary.name,
                image: primary.image,
                status: primary.status,
                runtime: "docker".to_owned(),
                custom_image: custom_img,
                instances,
            });
        }
        // No wait of the runtime comes after this, so the locks stay until the write has ended.
        // What it could not save, a later refresh does.
        let _ = lifecycle::save_listed(&self.app, until, &missing, &rows);
        // Another container than the one before, or one that does not run.
        let same = |row: &&lifecycle::LiveRow| {
            let before = existing.iter().find(|d| d.slug == row.slug);
            row.status == "running" && before.is_some_and(|d| d.container_id == row.container_id)
        };
        let other = rows.iter().filter(|row| !same(row)).map(|row| &row.slug);
        for slug in missing.iter().chain(other) {
            self.app.note_usage(slug, None, None);
        }
        lifecycle::list_deployments(&self.app)
    }

    // --- S21–S23: Custom Services ---

    /// S21: List all custom services in masked UI view (secret values omitted).
    pub fn list_custom_services(&self) -> Result<Vec<CustomServiceView>, String> {
        self.app.ready()?;
        let defs = catalog_ops::load_custom_definitions(&self.app)?;
        Ok(defs
            .into_iter()
            .map(|(slug, def)| custom_view(&slug, &def))
            .collect())
    }

    /// S22: Create (`slug == ""`) or update a custom service definition.
    pub fn save_custom_service(
        &self,
        slug: &str,
        definition: &CustomDefinition,
    ) -> Result<CustomServiceView, String> {
        self.app.ready()?;
        let (saved_slug, def) = catalog_ops::save_custom_definition(&self.app, slug, definition)?;
        self.reload_custom_overlay()?;
        Ok(custom_view(&saved_slug, &def))
    }

    /// S23: Delete a custom service definition (refused while deployed or busy).
    pub async fn delete_custom_service(&self, slug: &str) -> Result<(), String> {
        self.app.ready()?;
        if !is_custom_slug(slug) {
            return Err(say("go.services.custom.notCustom", &[("slug", slug)]));
        }
        let (_held, _guard) = self.locker.try_lock(slug).map_err(|e| match e {
            ContainerError::Busy(_) => say("go.services.custom.deploying", &[]),
            e => e.to_string(),
        })?;

        if lifecycle::get_deployment(&self.app, slug)?.is_some() {
            return Err(say("go.services.custom.stillDeployed", &[]));
        }
        let live = self
            .app
            .engines()
            .runtime
            .list(self.app.cancellation_token())
            .await
            .map_err(|e| {
                let what = say("go.services.custom.cannotTell", &[]);
                format!("{what}: {}", self.without_secrets(slug, &e.to_string()))
            })?;
        if live.iter().any(|c| c.slug == slug) {
            return Err(say("go.services.custom.containerExists", &[]));
        }

        catalog_ops::soft_delete_custom_definition(&self.app, slug)?;
        self.reload_custom_overlay()?;
        Ok(())
    }

    // --- S24: Container Drift & IgnoreDrift ---

    /// Compute drift findings for `shapes`, filtering out services ignored at their current fingerprint.
    pub fn container_drift_for_shapes(
        &self,
        shapes: &[ContainerShape],
    ) -> Result<BTreeMap<String, Vec<String>>, String> {
        self.app.ready()?;
        let app_dir = image_updates::app_dir_of(&self.app)?;
        let (cfg, _) = load_config(&app_dir)?;
        if cfg.drift_warnings_off {
            return Ok(BTreeMap::new());
        }
        let mut found = BTreeMap::new();
        for shape in shapes {
            if found.contains_key(&shape.slug) {
                continue;
            }
            let Some(svc) = self.catalog.get(&shape.slug) else {
                continue;
            };
            let custom_img = lifecycle::get_deployment(&self.app, &shape.slug)?
                .map(|d| d.custom_image)
                .unwrap_or_default();
            let diffs = shape_drift(&svc.docker, shape, &custom_img);
            if !diffs.is_empty() {
                let fp = shape_fingerprint(&svc.docker);
                if cfg.drift_ignored.get(&shape.slug).map(String::as_str) != Some(fp.as_str()) {
                    found.insert(shape.slug.clone(), diffs);
                }
            }
        }
        Ok(found)
    }

    /// S24: Mute drift warnings for `slug` at its current catalog fingerprint.
    pub fn ignore_drift(&self, slug: &str) -> Result<(), String> {
        self.app.ready()?;
        let svc = self.get_service(slug)?;
        let fp = shape_fingerprint(&svc.docker);
        let app_dir = image_updates::app_dir_of(&self.app)?;
        image_updates::update_config_locked(&app_dir, |cfg| {
            cfg.drift_ignored.insert(slug.to_owned(), fp);
            Ok(())
        })
    }

    // --- S25: EnableIsolation ---

    /// S25: Enable the LAN fence and redeploy every running container currently outside the fence.
    pub async fn enable_isolation(&self) -> Result<IsolationResult, String> {
        self.app.ready()?;
        let cancel = self.app.cancellation_token();
        let fence = Arc::clone(&self.app.engines().lan_fence);
        let status = {
            let _fence_guard = self.fence_lock.lock().await;
            fence.enable(cancel.clone()).await.map_err(|e| {
                self.emit_error("isolation", &e.to_string());
                e.to_string()
            })?
        };

        // N1: never claim services were moved onto the fence unless the fence is active & applied.
        if !deploy_rules::fence_is_active(&status) {
            let why = format!(
                "LAN fence did not become active (mode={:?}, state={:?})",
                status.mode, status.state
            );
            self.emit_error("isolation", &why);
            return Err(why);
        }

        let mut moved = Vec::new();
        let mut failed = BTreeMap::new();
        for slug in &status.outside {
            // The provider ended it, so it cannot be deployed. It runs on outside the fence, and
            // the user can remove it.
            if self.app.discontinued(slug) {
                failed.insert(slug.clone(), say("app.row.discontinued_title", &[]));
                continue;
            }
            // R3-m7: a custom service resolves through its saved definition, as a deploy does.
            if self.resolve_deploy_service(slug).is_err() {
                let why = say("go.app.isolation.unknownService", &[]);
                failed.insert(slug.clone(), why);
                continue;
            }
            match self
                .deploy(slug, &BTreeMap::new(), DeployOptions::default())
                .await
            {
                Ok(_) => moved.push(slug.clone()),
                Err(err) => {
                    failed.insert(slug.clone(), err.message);
                }
            }
        }
        let _ = fence.reconcile(cancel.clone()).await;
        let final_status = fence.status(cancel).await;
        Ok(IsolationResult {
            status: final_status,
            moved,
            failed,
        })
    }

    // --- S28–S31: Image Updates ---

    /// S28: Return normalized image-update settings, deployed apps, history, and running state.
    pub fn get_image_updates(&self) -> Result<ImageUpdatesView, String> {
        self.app.ready()?;
        let app_dir = image_updates::app_dir_of(&self.app)?;
        let (cfg, _) = load_config(&app_dir)?;
        let settings = normalize(cfg.image_updates.as_ref());

        let mut apps: Vec<ImageUpdateApp> = lifecycle::list_deployments(&self.app)?
            .into_iter()
            .filter(|d| !is_program(d))
            .map(|d| {
                let name = self
                    .catalog
                    .get(&d.slug)
                    .map(|s| s.name)
                    .unwrap_or_else(|| d.slug.clone());
                ImageUpdateApp { slug: d.slug, name }
            })
            .collect();
        apps.sort_by(|a, b| a.name.cmp(&b.name));

        let history =
            image_updates::list_image_updates(&self.app, IMAGE_UPDATE_HISTORY_LIMIT, |slug| {
                self.catalog
                    .get(slug)
                    .map(|s| s.name)
                    .unwrap_or_else(|| slug.to_owned())
            })?;

        Ok(ImageUpdatesView {
            settings,
            settle_seconds: DEFAULT_SETTLE_SECONDS,
            apps,
            history,
            running: self.update_guard.is_running(),
        })
    }

    /// S29: Save image-update mode, hour, and per-app overrides under `config.json.lock`.
    pub fn save_image_updates(
        &self,
        mode: &str,
        hour: i32,
        apps: &BTreeMap<String, String>,
    ) -> Result<ImageUpdates, String> {
        self.app.ready()?;
        let app_dir = image_updates::app_dir_of(&self.app)?;
        image_updates::update_config_locked(&app_dir, |cfg| {
            let current = normalize(cfg.image_updates.as_ref());
            let next = validate_and_merge(&current, mode, hour, apps)?;
            cfg.image_updates = Some(next.clone());
            Ok(next)
        })
    }

    /// S30: Run an image-update check across all deployed services, in slug order, and
    /// return what happened per app (Go `runReservedImageUpdates`,
    /// `app_image_updates.go:196-248`, and `imageupdates.Run`, `imageupdates.go:287-307`).
    ///
    /// When `force` is false (daily job S31), skips unless `is_due`, and stamps `last_run`
    /// once the run ends without being cancelled.
    pub async fn run_image_updates(&self, force: bool) -> Result<BTreeMap<String, String>, String> {
        self.run_image_updates_until(force, &CancellationToken::new())
            .await
    }

    /// [`Self::run_image_updates`], also stopped by `stop` (the daily ticker's token): no
    /// further app is checked and no update gap is waited out once either token is
    /// cancelled. An update already running keeps the app's own token, so the engine
    /// still finishes or rolls back that replacement.
    pub async fn run_image_updates_until(
        &self,
        force: bool,
        stop: &CancellationToken,
    ) -> Result<BTreeMap<String, String>, String> {
        let run = self.reserve_image_updates()?;
        self.run_reserved_image_updates(run, force, stop).await
    }

    /// Take the run of this computer, before anybody is told that one began (Go
    /// `reserveImageUpdates`). An error when another one goes on, here or in another process.
    pub fn reserve_image_updates(&self) -> Result<ActiveUpdateRun, String> {
        self.app.ready()?;
        let app_dir = image_updates::app_dir_of(&self.app)?;
        let run = self.update_guard.try_acquire(&app_dir)?;
        run.ok_or_else(|| say("go.imageupdates.running", &[]))
    }

    /// The run itself, with what [`Self::reserve_image_updates`] gave.
    pub async fn run_reserved_image_updates(
        &self,
        _run: ActiveUpdateRun,
        force: bool,
        stop: &CancellationToken,
    ) -> Result<BTreeMap<String, String>, String> {
        let app_dir = image_updates::app_dir_of(&self.app)?;

        let (cfg, _) = load_config(&app_dir)?;
        let settings = normalize(cfg.image_updates.as_ref());
        let now = Local::now();
        if !force && !is_due(&settings, now) {
            return Ok(BTreeMap::new());
        }

        let mut slugs: Vec<String> = lifecycle::list_deployments(&self.app)?
            .into_iter()
            .filter(|d| !is_program(d))
            .map(|d| d.slug)
            .collect();
        slugs.sort();
        let cancel = self.app.cancellation_token();
        let stopped = || cancel.is_cancelled() || stop.is_cancelled();
        let mut outcomes = BTreeMap::new();
        for slug in slugs {
            if stopped() {
                break;
            }
            let mode = effective_mode(&settings, &slug).to_owned();
            let (outcome, err) = self.update_service(&slug, &mode).await;
            // The pause follows every deploy, whatever its row says (Go imageupdates.go:296-305).
            let recreated = matches!(
                outcome.as_str(),
                RESULT_UPDATED | RESULT_ROLLED_BACK | RESULT_FAILED
            );
            let outcome = match err {
                Some(err) => {
                    if !self.app.only_closing(&err) {
                        self.emit_error("image_updates", &format!("{slug}: {err}"));
                    }
                    RESULT_ERROR.to_owned()
                }
                None => outcome,
            };
            if matches!(
                outcome.as_str(),
                RESULT_CURRENT | RESULT_UPDATED | RESULT_PINNED | RESULT_OFF
            ) {
                let _ = image_updates::clear_image_updates(&self.app, &slug);
            }
            outcomes.insert(slug, outcome);
            if recreated {
                let gap = self.update_gap.lock().map(|g| *g).unwrap_or(UPDATE_GAP);
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = stop.cancelled() => {}
                    _ = tokio::time::sleep(gap) => {}
                }
            }
        }

        if !force && !stopped() {
            let today = today_str(now);
            let _ = image_updates::update_config_locked(&app_dir, |c| {
                let mut norm = normalize(c.image_updates.as_ref());
                norm.last_run = today;
                c.image_updates = Some(norm);
                Ok(())
            });
        }

        Ok(outcomes)
    }

    /// Check one app and act on `mode` (Go `imageupdates.UpdateService`,
    /// `imageupdates.go:193-273`). The check compares the build the tag names with the one
    /// the container runs by image ID. Returns the outcome and an error for the log.
    async fn update_service(&self, slug: &str, mode: &str) -> (String, Option<String>) {
        if mode == MODE_OFF {
            return (RESULT_OFF.to_owned(), None);
        }
        let cancel = self.app.cancellation_token();
        let runtime = Arc::clone(&self.app.engines().runtime);
        // Check (Go CheckImage, imageupdate.go:100-139).
        let details = match runtime.inspect(slug, 1, cancel.clone()).await {
            Ok(d) => d,
            Err(cashpilot_desktop_app::ContainerError::NotFound(_)) => {
                return (RESULT_UNKNOWN.to_owned(), None);
            }
            Err(e) => return (String::new(), Some(e.to_string())),
        };
        let Ok(svc) = self.resolve_deploy_service(slug) else {
            return (RESULT_UNKNOWN.to_owned(), None);
        };
        let rt_status = runtime.status(cancel.clone()).await;
        let facts = deploy_rules::daemon_facts_from_status(&rt_status);
        let arch = if facts.architecture.trim().is_empty() {
            host_arch_family().to_owned()
        } else {
            facts.architecture.clone()
        };
        let Some(tag_ref) = deploy_rules::follow_ref(&svc, &arch) else {
            return (RESULT_PINNED.to_owned(), None);
        };
        // Read before the pull: an engine can drop a build once its tag names another one.
        let running = match details.image_digest.as_str() {
            "" => None,
            id => runtime.local_image(id, cancel.clone()).await.ok().flatten(),
        };
        if let Err(e) = runtime.pull(&tag_ref, cancel.clone()).await {
            return (String::new(), Some(e.to_string()));
        }
        let latest = match runtime.local_image(&tag_ref, cancel.clone()).await {
            Ok(read) => read,
            Err(e) => return (String::new(), Some(e.to_string())),
        };
        let Some(latest) = latest.filter(|_| !details.container_id.is_empty()) else {
            return (RESULT_UNKNOWN.to_owned(), None);
        };
        if details.image_digest == latest.id {
            return (RESULT_CURRENT.to_owned(), None);
        }
        // Nobody knows whether the other build is newer. Go compares the IDs all the same.
        let Some(running) = running else {
            return (RESULT_UNKNOWN.to_owned(), None);
        };
        // The tag can name an older build than the one that runs. Never go back.
        let made = |image: &LocalImage| DateTime::parse_from_rfc3339(&image.created).ok();
        let older = matches!((made(&latest), made(&running)), (Some(l), Some(r)) if l < r);
        if running.id == latest.id || older {
            return (RESULT_CURRENT.to_owned(), None);
        }
        let digest_of = |image: &LocalImage| {
            cashpilot_docker_engine::repo_digest(&image.repo_digests, &tag_ref)
        };
        let mut rec = ImageUpdateRecord {
            slug: slug.to_owned(),
            old_digest: digest_of(&running),
            new_digest: digest_of(&latest),
            old_image: running.id,
            new_image: latest.id.clone(),
            ..ImageUpdateRecord::default()
        };
        let latest = latest.id;
        // A build that already failed here is never tried again; a newer one is.
        let hold_key = format!("{slug}\0{latest}");
        let undone = self
            .update_holds
            .lock()
            .ok()
            .and_then(|h| h.get(&hold_key).cloned());
        let seen_rolled_back =
            image_updates::image_update_seen(&self.app, slug, &latest, &[RESULT_ROLLED_BACK]);
        if let Some(undone) = undone {
            return match seen_rolled_back {
                Err(e) => (RESULT_HELD.to_owned(), Some(e)),
                Ok(true) => (RESULT_HELD.to_owned(), None),
                Ok(false) => (
                    RESULT_HELD.to_owned(),
                    image_updates::record(&self.app, &undone).err(),
                ),
            };
        }
        match seen_rolled_back {
            Err(e) => return (RESULT_HELD.to_owned(), Some(e)),
            Ok(true) => return (RESULT_HELD.to_owned(), None),
            Ok(false) => {}
        }
        if mode == MODE_NOTIFY {
            return (
                RESULT_AVAILABLE.to_owned(),
                self.record_once(rec, RESULT_AVAILABLE).err(),
            );
        }
        // Read for each app right after its check, as Go does (`app_image_updates.go:266-273`):
        // an earlier app's update takes minutes, and the owner can redeploy meanwhile.
        let shapes = runtime.container_shapes(cancel.clone()).await;
        if matches!(shapes, Err(ContainerError::Cancelled)) {
            return (String::new(), Some(ContainerError::Cancelled.to_string()));
        }
        let shapes = shapes.ok();
        let mut why =
            self.image_update_blocker(slug, &svc, &details.container_id, shapes.as_deref());
        if why.is_none() && details.status != "running" {
            why = Some(say("go.imageupdates.notRunning", &[]));
        }
        if let Some(why) = why {
            rec.detail = why;
            return (
                RESULT_SKIPPED.to_owned(),
                self.record_once(rec, RESULT_SKIPPED).err(),
            );
        }
        let deployed = self
            .deploy(
                slug,
                &BTreeMap::new(),
                DeployOptions {
                    follow_tag: true,
                    expected_container: Some(details.container_id.clone()),
                    settle_seconds: DEFAULT_SETTLE_SECONDS,
                    expect_image: Some(latest.clone()),
                    ..DeployOptions::default()
                },
            )
            .await;
        match deployed {
            Ok(_) => {
                rec.result = RESULT_UPDATED.to_owned();
                (
                    RESULT_UPDATED.to_owned(),
                    image_updates::record(&self.app, &rec).err(),
                )
            }
            // The build did not fail, and the next run tries it again.
            Err(failed) if self.app.only_closing(&failed.message) => {
                (String::new(), Some(failed.message))
            }
            Err(DeployFailure {
                message: err,
                undone,
                ..
            }) => {
                // Go app_image_updates.go:291-293 and imageupdates.go:241-262: the
                // engine's own undo, read by type, is what holds the build.
                let rolled_back = undone.is_some();
                rec.detail = undone.unwrap_or_else(|| err.clone());
                rec.result = if rolled_back {
                    RESULT_ROLLED_BACK
                } else {
                    RESULT_FAILED
                }
                .to_owned();
                if rolled_back && let Ok(mut holds) = self.update_holds.lock() {
                    // Held at once: a row that cannot be written must not free the build.
                    holds.insert(hold_key, rec.clone());
                }
                let outcome = rec.result.clone();
                match image_updates::record(&self.app, &rec) {
                    Ok(()) => (outcome, None),
                    Err(rec_err) => (outcome, Some(format!("{err}; {rec_err}"))),
                }
            }
        }
    }

    /// Write `rec` with `result` unless a row already names its new build (Go `recordOnce`).
    fn record_once(&self, mut rec: ImageUpdateRecord, result: &str) -> Result<(), String> {
        if image_updates::image_update_seen(&self.app, &rec.slug, &rec.new_image, &[result])? {
            return Ok(());
        }
        rec.result = result.to_owned();
        image_updates::record(&self.app, &rec)
    }

    /// Why `slug` is not updated by itself, or `None` (Go `imageUpdateBlocker`,
    /// `app_image_updates.go:318-364`, with its English texts). `shapes` is what the
    /// runtime said about its containers (`None` when it could not say), and
    /// `container_id` is the container the update would replace.
    fn image_update_blocker(
        &self,
        slug: &str,
        svc: &ServiceRecord,
        container_id: &str,
        shapes: Option<&[cashpilot_desktop_app::ContainerShape]>,
    ) -> Option<String> {
        let dep = match lifecycle::get_deployment(&self.app, slug) {
            Ok(Some(dep)) => dep,
            _ => return Some(say("go.imageupdates.blocker.noRecord", &[])),
        };
        if deploy_rules::is_retired_status(&svc.status) {
            return Some(say("go.imageupdates.blocker.retired", &[]));
        }
        if svc.docker.fence_gated || svc.docker.gpu.is_some() {
            return Some(say("go.imageupdates.blocker.pinnedRights", &[]));
        }
        if !dep.custom_image.is_empty() {
            return Some(say("go.imageupdates.blocker.chosenImage", &[]));
        }
        if dep.instances > 1 {
            let n = dep.instances.to_string();
            return Some(say("go.imageupdates.blocker.copies", &[("n", &n)]));
        }
        let has_route: bool = self
            .app
            .with_store(|store| {
                store
                    .connection()
                    .query_row("SELECT 1 FROM routes WHERE slug = ?1", [slug], |row| {
                        row.get::<_, i64>(0)
                    })
                    .optional()
                    .ok()
                    .flatten()
                    .is_some()
            })
            .unwrap_or(true);
        if has_route {
            return Some(say("go.imageupdates.blocker.proxied", &[]));
        }
        // Unknown is not clean. Go asks that only for a service of the user, and finds no
        // difference in a container that it could not read.
        let replaced = shapes.and_then(|all| all.iter().find(|s| s.id == container_id));
        let (Some(shapes), Some(replaced)) = (shapes, replaced) else {
            return Some(say("go.imageupdates.blocker.mountsUnread", &[]));
        };
        // The app's first container that differs from what a redeploy builds (Go
        // `ContainerDrift`, `internal/services/container_drift.go:20-47`).
        let of_app = shapes.iter().filter(|s| s.slug == slug);
        let mut drift =
            of_app.map(|s| cashpilot_docker_engine::shape_drift(&svc.docker, s, &dep.custom_image));
        if let Some(found) = drift.find(|found| !found.is_empty()) {
            let what = found.join("; ");
            return Some(say("go.imageupdates.blocker.drift", &[("what", &what)]));
        }
        if svc.custom || is_custom_slug(slug) {
            // The replacement would leave an anonymous volume behind.
            let loose = cashpilot_docker_engine::loose_mounts(&svc.docker, replaced);
            if !loose.is_empty() {
                let paths = loose.join(", ");
                let paths = [("paths", paths.as_str())];
                return Some(say("go.imageupdates.blocker.imageVolume", &paths));
            }
        }
        None
    }

    /// S31: Start the daily image-update background ticker task, cancelled via `cancel`.
    pub fn start_image_updates(
        self: &Arc<Self>,
        tick_interval: Duration,
        cancel: CancellationToken,
    ) -> JoinHandle<()> {
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(tick_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Skip immediate tick so startup does not block.
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = ticker.tick() => {
                        let _ = mgr.run_image_updates_until(false, &cancel).await;
                    }
                }
            }
        })
    }

    // --- B11: ExportCompose ---

    /// B11: Generate a `docker-compose.yml` for `slugs` and optional `arch`, optionally writing to `save_path`.
    ///
    /// An AMD or Intel GPU entry names the render node a deploy on this computer would
    /// pass in, read from the daemon the runtime reaches (Go `app.go:2858-2860`,
    /// `runtime.HostGPUDevices`), or the entry is refused when that node cannot be known.
    pub async fn export_compose(
        &self,
        slugs: &[String],
        arch: &str,
        save_path: Option<&Path>,
    ) -> Result<String, String> {
        self.app.ready()?;
        let status = self
            .app
            .engines()
            .runtime
            .status(self.app.cancellation_token())
            .await;
        let host = read_host_gpus(&deploy_rules::daemon_facts_from_status(&status));
        self.export_compose_on(slugs, arch, save_path, &host)
    }

    /// [`Self::export_compose`] on a read of this computer's GPUs already made.
    fn export_compose_on(
        &self,
        slugs: &[String],
        arch: &str,
        save_path: Option<&Path>,
        host: &HostGpus,
    ) -> Result<String, String> {
        self.app.ready()?;
        let mut selected = Vec::with_capacity(slugs.len());
        for slug in slugs {
            let unknown = || say("go.compose.unknownService", &[("slug", slug)]);
            selected.push(self.catalog.get(slug).ok_or_else(unknown)?);
        }
        let opts = ComposeOptions {
            arch: if arch.trim().is_empty() {
                host_arch_family().to_owned()
            } else {
                arch.trim().to_owned()
            },
            hostname: cashpilot_desktop_app::device_hostname(),
        };
        let yaml = generate_compose(&selected, &opts, |grant| {
            cashpilot_docker_engine::host_gpu_devices_on(host, grant)
        })?;
        if let Some(path) = save_path {
            write_compose_file(path, &yaml)?;
        }
        Ok(yaml)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_deploy_spec(
    svc: &ServiceRecord,
    image: &str,
    env: &BTreeMap<String, String>,
    instance: u32,
    opts: &DeployOptions,
    host_gpus: &HostGpus,
    fenced: Option<&'static str>,
    fence_mode: &str,
    daemon_os_type: &str,
) -> Result<DeploySpec, String> {
    let mut spec = DeploySpec::default();
    spec.slug = svc.slug.clone();
    spec.image = image.to_owned();
    spec.instance = instance;
    spec.follow_tag = opts.follow_tag;
    spec.expected_container = opts.expected_container.clone();
    spec.settle_seconds = opts.settle_seconds;
    spec.expect_image = opts.expect_image.clone();
    spec.cap_add = svc.docker.cap_add.clone();
    // N3: stop_timeout from catalog (Storj 300s, default 30s; Go internal/runtime/mounts.go:23-28).
    spec.stop_timeout_secs = Some(svc.docker.stop_timeout_seconds());
    // m-b: container Hostname matches container name (Go internal/runtime/runtime.go:397).
    spec.hostname = Some(container_name(&svc.slug, instance));

    // N9: apply Go copyEnv (-N for {hostname}-derived keys) and renameDeviceIDs (SHAKE-256)
    // (Go internal/runtime/copies.go:70-83, internal/runtime/deviceid.go:50-77).
    let mut resolved_env = env.clone();
    deploy_rules::apply_copy_env(svc, &mut resolved_env, instance)?;
    spec.env = resolved_env;

    // N2: CWE-78 fix — tokenize trusted command template FIRST, then substitute per token
    // (Go internal/runtime/runtime.go:2236-2246).
    if !svc.docker.command.trim().is_empty() {
        spec.command = deploy_rules::build_command_args(svc.docker.command.trim(), &spec.env);
    }

    // M6: Enforce device allowlist (/dev/net/tun only for declared devices).
    for raw_dev in &svc.docker.devices {
        let entry = raw_dev.trim();
        if entry.is_empty() {
            continue;
        }
        let host_dev = entry.split(':').next().unwrap_or("").trim();
        if !is_allowed_device(host_dev) {
            return Err(format!(
                "{} declares disallowed host device {host_dev:?}",
                svc.name
            ));
        }
        spec.devices.push(entry.to_owned());
    }

    // N3: Serial device mapping (onocoy `serial_devices: true`; Go runtime.go:1907-1922).
    if let Some(serial_dev) = deploy_rules::resolve_serial_device(svc, &spec.env, instance)? {
        spec.devices.push(serial_dev);
    }

    // M7 / N8: Wire NVIDIA (count 1 or all) and AMD/Intel host GPU resources into DeploySpec.
    if let Some(grant) = &svc.docker.gpu {
        if svc.custom || is_custom_slug(&svc.slug) {
            return Err("custom services cannot request GPU access".to_owned());
        }
        if instance > 1 {
            return Err("GPU access is only supported on the primary container copy".to_owned());
        }
        let gpu_res = build_gpu_resources(Some(grant), host_gpus)?;
        spec.gpus.extend(gpu_res.device_requests);
        spec.devices.extend(gpu_res.devices);
    }

    // N3 / N4 / C3: Carry Docker-only catalog fields via stripped internal hint labels + real labels.
    if !svc.docker.mem_limit.trim().is_empty() {
        spec.labels.insert(
            LABEL_MEM_LIMIT_HINT.to_owned(),
            svc.docker.mem_limit.trim().to_owned(),
        );
    }
    if !svc.docker.mem_reservation.trim().is_empty() {
        spec.labels.insert(
            LABEL_MEM_RESERVATION_HINT.to_owned(),
            svc.docker.mem_reservation.trim().to_owned(),
        );
    }
    if let Some(oom) = svc.docker.oom_score_adj {
        spec.labels
            .insert(LABEL_OOM_SCORE_ADJ_HINT.to_owned(), oom.to_string());
    }
    if svc.docker.cpu_shares != 0 {
        spec.labels.insert(
            LABEL_CPU_SHARES_HINT.to_owned(),
            svc.docker.cpu_shares.to_string(),
        );
    }
    if !svc.docker.entrypoint.is_empty() {
        let ep_json = serde_json::to_string(&svc.docker.entrypoint)
            .map_err(|e| format!("serialize entrypoint: {e}"))?;
        spec.labels
            .insert(LABEL_ENTRYPOINT_HINT.to_owned(), ep_json);
    }
    if !svc.docker.runtime.trim().is_empty() {
        spec.labels.insert(
            LABEL_RUNTIME_HINT.to_owned(),
            svc.docker.runtime.trim().to_owned(),
        );
    }
    if svc.docker.disables_init() {
        spec.labels
            .insert(LABEL_DISABLE_INIT_HINT.to_owned(), "true".to_owned());
    }
    if svc.docker.fence_gated {
        spec.labels
            .insert(LABEL_FENCE_GATED.to_owned(), "true".to_owned());
    }
    if svc.custom || is_custom_slug(&svc.slug) {
        spec.labels
            .insert(LABEL_CUSTOM.to_owned(), "true".to_owned());
    }

    // N1 / R3-4: the network was settled by `network_for_deploy` (Go runtime.go:464-474);
    // `isolate` puts a bridge earner on the fenced network (lanfence.go:1283-1289), then
    // fenceGateProblem refuses a gated service anywhere else (runtime.go:1813-1831).
    let linux_daemon = daemon_os_type.is_empty() || daemon_os_type.eq_ignore_ascii_case("linux");
    let raw_net = svc.docker.network_mode.trim();
    let resolved_net = match fenced {
        Some(net) if svc.docker.bridge_network() && linux_daemon => Some(net.to_owned()),
        _ if raw_net.is_empty() => None,
        _ => Some(raw_net.to_owned()),
    };
    let effective_net_str = resolved_net.as_deref().unwrap_or(raw_net);
    if let Some(problem) =
        deploy_rules::fence_gate_problem(svc, effective_net_str, fenced, daemon_os_type, fence_mode)
    {
        return Err(problem);
    }
    // The mode the container is created with, for onlyOnFence on a runtime that echoes
    // spec labels (the engine strips this hint and reports Docker's own value).
    spec.labels.insert(
        LABEL_NETWORK_MODE_HINT.to_owned(),
        resolved_net.clone().unwrap_or_else(|| "bridge".to_owned()),
    );
    spec.network = resolved_net;
    if opts.settle_seconds > 0 {
        let signals = deploy_rules::settle_signals(svc);
        if !signals.is_empty() {
            spec.labels.insert(
                LABEL_HEALTH_SIGNALS_HINT.to_owned(),
                serde_json::to_string(&signals).map_err(|e| format!("serialize signals: {e}"))?,
            );
        }
    }

    // N9: Use CopyVolumes(instance) for volume_per_copy services (Go runtime.go:384-385).
    for vol in svc.docker.copy_volumes(instance) {
        let parts: Vec<&str> = vol.split(':').collect();
        if parts.len() >= 2 {
            let source = deploy_rules::substitute_vars(parts[0], &spec.env);
            let target = parts[1].to_owned();
            let read_only = parts.get(2).is_some_and(|m| *m == "ro");
            let kind =
                if source.starts_with('/') || source.starts_with('.') || source.starts_with('~') {
                    "bind".to_owned()
                } else {
                    "volume".to_owned()
                };
            spec.mounts.push(MountSpec {
                source,
                target,
                read_only,
                kind,
            });
        }
    }

    // C2 / N3: Static ports + ui_port + udp_port_range (Go internal/runtime/runtime.go:1689-1782).
    spec.ports = deploy_rules::build_service_ports(&svc.docker, &spec.env)?;

    // M1: Fence-gated services (e.g. Mysterium) use restart policy "no" so Docker does not
    // auto-restart them across reboot before Desktop re-verifies the LAN fence
    // (Go internal/runtime/runtime.go:539-546).
    spec.restart_policy = Some(
        if svc.docker.fence_gated {
            "no"
        } else {
            "unless-stopped"
        }
        .to_owned(),
    );
    Ok(spec)
}

/// The most copies of a service on one computer (Go `MaxInstances`).
const MAX_INSTANCES: u32 = 10;

/// What of `values` and of the definition of `svc` no text may show: secrets, what the catalog does
/// not know, and mail addresses. A folder or a device name stays, because an error needs it. Only
/// the values: two places can use one name for different ones, and each of them has to go.
fn secrets_of(svc: Option<&ServiceRecord>, values: &BTreeMap<String, String>) -> BTreeSet<String> {
    let fields = svc.map_or(&[][..], |svc| &svc.docker.env[..]);
    let hidden = |(key, value): &(&String, &String)| {
        let field = fields.iter().find(|f| f.key == **key);
        field.is_none_or(|f| f.secret) || value.contains('@')
    };
    let typed = values.iter().filter(hidden);
    let own = fields.iter().filter(|f| f.secret);
    let own = own.map(|f| f.default.clone());
    typed.map(|(_, value)| value.clone()).chain(own).collect()
}

/// `text` without any of `values`. All of them go in one pass, the longest first, so nothing is
/// left of a value that has another one in it.
fn without_values(text: &str, values: &BTreeSet<String>) -> String {
    let numbered = values.iter().enumerate();
    let numbered = numbered.map(|(at, value)| (at.to_string(), value.clone()));
    scrub_credentials(text, &numbered.collect())
}

/// What a removal of `plan` did, for the history. `gone`: somebody else had removed the
/// container of the service itself. `data_left`: Docker kept a volume that had to go. The plan
/// itself can leave one too, for example a named volume that only a set-aside container has.
fn removed_detail(plan: &RemovalPlan, gone: bool, deleted: bool, data_left: bool) -> &'static str {
    let mut taken = plan.taken.iter();
    let others = taken.any(|c| c.id != plan.container_id);
    match (gone, others, deleted) {
        (true, false, _) => "the container was already gone; the row is cleared, stored data kept",
        _ if data_left || (deleted && plan.keeps_data) => {
            "container removed, some of its stored data is left"
        }
        (true, true, true) => {
            "the container was already gone, so its stored data is kept; the other containers of the service were removed with their data"
        }
        (true, true, false) => {
            "the container was already gone; the other containers of the service were removed, stored data kept"
        }
        (false, _, true) => "container and stored data removed",
        (false, _, false) => "container removed, stored data kept",
    }
}

/// `err` with the copies' volumes left on disk so far joined after it (Go
/// `withVolumesLeft`, services/manager.go:1124-1126, `errors.Join`).
fn with_volumes_left(err: String, volumes_left: &[String]) -> String {
    std::iter::once(err)
        .chain(volumes_left.iter().cloned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    impl ServiceManager {
        /// [`Self::deploy`] with one text for everything that the user has to know.
        async fn deploy_service(
            &self,
            slug: &str,
            values: &BTreeMap<String, String>,
            opts: DeployOptions,
        ) -> Result<DeploymentRecord, String> {
            let done = self.deploy(slug, values, opts).await;
            let done = done.map_err(|e| e.message)?;
            let mut told = done.volumes_left;
            if let Logins::NotSaved(why) = done.logins {
                told.insert(0, why);
            }
            if told.is_empty() {
                Ok(done.record)
            } else {
                Err(told.join("\n"))
            }
        }

        async fn deploy_service_leaving_route(
            &self,
            slug: &str,
            values: &BTreeMap<String, String>,
            image: Option<String>,
            instances: Option<u32>,
            proxy: i64,
        ) -> Result<DeploymentRecord, String> {
            let opts = DeployOptions {
                image,
                instances,
                leave_route: Some(proxy),
                ..DeployOptions::default()
            };
            self.deploy_service(slug, values, opts).await
        }
    }

    #[test]
    fn later_deploy_errors_keep_copy_volume_details() {
        assert_eq!(
            with_volumes_left(
                "database write failed".to_owned(),
                &["copy volume left".to_owned()]
            ),
            "database write failed\ncopy volume left"
        );
    }

    /// A stand-in credential value, built at run time so no fixture is shaped like a
    /// real key or password.
    fn sample(tag: &str) -> String {
        ["sample", tag, "value"].join("-")
    }

    /// A value with a space, quotes and a flag, which must stay one argv element.
    fn argv_probe() -> String {
        ["pa ss", "'quote'", "-device evil"].join(" ")
    }
    use cashpilot_desktop_app::traits::BoxFuture;
    use cashpilot_desktop_app::traits::container as ct;
    use cashpilot_desktop_app::{
        AppEvent, Engines, FakeCatalogProvider, FakeContainerRuntime, FakeFirewall, FakeKeychain,
        FakeLanFence, FakePairingEnroller, FakeSchedulerProvider, FakeServiceRegistrar,
        FakeUpstreamProvider, FenceStatus, FirewallError, LanFence, RecordingEventSink,
        StartupOptions,
    };

    struct TestHarness {
        _tmp: tempfile::TempDir,
        app: Arc<DesktopApp>,
        runtime: Arc<FakeContainerRuntime>,
        fence: Arc<FakeLanFence>,
        mgr: Arc<ServiceManager>,
        shown: Arc<RecordingEventSink>,
    }

    impl TestHarness {
        /// The ID of the container that an image update would replace.
        async fn container(&self, slug: &str) -> String {
            let cancel = CancellationToken::new();
            let read = self.runtime.inspect(slug, 1, cancel).await;
            read.unwrap().container_id
        }

        /// That container is as the catalog says.
        async fn no_drift(&self, slug: &str) {
            let spec = self.mgr.get_service(slug).unwrap().docker;
            let target = |v: &String| v.split(':').nth(1).unwrap().to_owned();
            let shape = ct::ContainerShape {
                id: self.container(slug).await,
                slug: slug.to_owned(),
                instance: 1,
                mounts: spec.volumes.iter().map(target).collect(),
                env_keys: spec.env.iter().map(|e| e.key.clone()).collect(),
                ..Default::default()
            };
            self.runtime.set_shapes(Some(vec![shape]));
        }
    }

    fn setup_harness() -> TestHarness {
        setup_harness_with(&[])
    }

    /// [`setup_harness`] with more catalog entries, as `(file name, YAML)`.
    fn setup_harness_with(extra: &[(&str, &str)]) -> TestHarness {
        let tmp = tempfile::tempdir().unwrap();
        let services_dir = tmp.path().join("services");
        std::fs::create_dir_all(&services_dir).unwrap();
        for (file, yaml) in extra {
            std::fs::write(services_dir.join(file), yaml).unwrap();
        }
        std::fs::write(
            services_dir.join("pawns.yml"),
            r#"
name: Pawns.app
slug: pawns
category: bandwidth
status: active
description: Share bandwidth
short_description: Bandwidth sharing
docker:
  image: iproyal/pawns-cli:latest
  cap_add:
    - NET_RAW
  volume_per_copy: true
  volumes:
    - pawns-data:/data
  env:
    - key: PAWNS_EMAIL
      required: true
      default: ""
requirements:
  residential_ip: true
  devices_per_ip: 1
"#,
        )
        .unwrap();

        let catalog = Arc::new(Catalog::load(&services_dir).unwrap());
        let runtime = Arc::new(FakeContainerRuntime::default());
        let fence = Arc::new(FakeLanFence::new(FenceStatus {
            mode: "off".to_owned(),
            setting: "auto".to_owned(),
            state: "n/a".to_owned(),
            outside: vec!["pawns".to_owned()],
            ..FenceStatus::default()
        }));
        let engines = Engines {
            runtime: runtime.clone(),
            lan_fence: fence.clone(),
            keychain: Arc::new(FakeKeychain::default()),
            registrar: Arc::new(FakeServiceRegistrar::default()),
            firewall: Arc::new(FakeFirewall::default()),
            pairing: Arc::new(FakePairingEnroller::default()),
            catalog: Arc::new(FakeCatalogProvider::default()),
            scheduler: Arc::new(FakeSchedulerProvider::default()),
            upstream: Arc::new(FakeUpstreamProvider::default()),
        };
        let shown = Arc::new(RecordingEventSink::new());
        let app = Arc::new(DesktopApp::new(engines, shown.clone()));
        let app_dir = tmp.path().join("app");
        app.startup(StartupOptions::new(&app_dir)).unwrap();
        let mgr = Arc::new(ServiceManager::new(Arc::clone(&app), catalog));
        mgr.set_update_gap(Duration::ZERO);
        TestHarness {
            _tmp: tmp,
            app,
            runtime,
            fence,
            mgr,
            shown,
        }
    }

    /// A GPU miner entry of `vendor` for the B11 tests.
    fn gpu_entry(slug: &str, name: &str, gpu: &str) -> (String, String) {
        (
            format!("{slug}.yml"),
            format!(
                "name: {name}\nslug: {slug}\ncategory: compute\nstatus: active\ndescription: Computes\nshort_description: Computes\ndocker:\n  image: example/{slug}@sha256:{digest}\n  runtime: runc\n  gpu:\n{gpu}requirements:\n  gpu: true\n",
                // The catalog takes a GPU entry only with a digest-pinned image.
                digest = "0".repeat(64),
            ),
        )
    }

    fn gpu_harness() -> TestHarness {
        let entries = [
            gpu_entry(
                "amd-miner",
                "AMD Miner",
                "    vendor: amd\n    rocm: true\n",
            ),
            gpu_entry("intel-miner", "Intel Miner", "    vendor: intel\n"),
            gpu_entry("nvidia-miner", "NVIDIA Miner", "    vendor: nvidia\n"),
        ];
        let extra: Vec<(&str, &str)> = entries
            .iter()
            .map(|(f, y)| (f.as_str(), y.as_str()))
            .collect();
        setup_harness_with(&extra)
    }

    /// Go `fakeSysfs` with the vector of `TestHostGPUDevicesIsWhatTheDeployPassesIn`
    /// (gpu_test.go:261-266): an Intel GPU on renderD128, an AMD one on renderD129, and
    /// /dev/kfd, on a daemon that shares this kernel.
    fn go_gpu_host(root: &Path) -> HostGpus {
        let write = |path: std::path::PathBuf, value: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("{value}\n")).unwrap();
        };
        for (name, vendor) in [("0000_00_02.0", "0x8086"), ("0000_03_00.0", "0x1002")] {
            let dir = root.join("bus/pci/devices").join(name);
            write(dir.join("class"), "0x030000");
            write(dir.join("vendor"), vendor);
        }
        for (node, vendor) in [
            ("renderD128", "0x8086"),
            ("renderD129", "0x1002"),
            ("card0", "0x1002"),
        ] {
            write(
                root.join("class/drm").join(node).join("device/vendor"),
                vendor,
            );
        }
        write(root.join("class/kfd/kfd/dev"), "511:0");
        let release = root.join("osrelease");
        write(release.clone(), "6.8.0-generic");
        let facts = cashpilot_docker_engine::DaemonFacts {
            daemon_host: "unix:///var/run/docker.sock".to_owned(),
            hostname: "minerbox".to_owned(),
            os_type: "linux".to_owned(),
            ..Default::default()
        };
        let host = cashpilot_docker_engine::read_host_gpus_from(
            &facts,
            "linux",
            root,
            &release,
            Some("minerbox"),
        );
        assert!(host.conclusive, "{}", host.reason);
        host
    }

    /// B11 (Go compose.go:244-277, app.go:2858-2860): an AMD or Intel entry exports the
    /// render node a deploy on this computer passes in, as `path:path`; NVIDIA stays a
    /// device reservation.
    #[test]
    fn b11_gpu_export_names_this_computers_render_node() {
        let h = gpu_harness();
        let tmp = tempfile::tempdir().unwrap();
        let host = go_gpu_host(tmp.path());
        let export = |slug: &str| {
            h.mgr
                .export_compose_on(&[slug.to_owned()], "amd64", None, &host)
                .unwrap()
        };

        let amd = export("amd-miner");
        assert!(
            amd.contains(
                "    devices:\n      - \"/dev/dri/renderD129:/dev/dri/renderD129\"\n      - \"/dev/kfd:/dev/kfd\"\n"
            ),
            "{amd}"
        );
        assert!(
            !amd.contains("renderD128"),
            "the Intel node went to AMD: {amd}"
        );

        let intel = export("intel-miner");
        assert!(
            intel.contains("    devices:\n      - \"/dev/dri/renderD128:/dev/dri/renderD128\"\n"),
            "{intel}"
        );
        assert!(!intel.contains("/dev/kfd"), "{intel}");

        let nvidia = export("nvidia-miner");
        assert!(
            nvidia.contains(
                "            - driver: nvidia\n              count: 1\n              capabilities: [gpu]\n"
            ),
            "{nvidia}"
        );
        assert!(!nvidia.contains("/dev/dri/"), "{nvidia}");
    }

    /// B11: when the render node cannot be known, the entry is refused with Go's text
    /// (compose.go:270-274), never exported without its GPU.
    #[test]
    fn b11_gpu_export_refuses_when_the_node_cannot_be_known() {
        let h = gpu_harness();
        let unknown = HostGpus {
            conclusive: false,
            reason: "the container runtime did not say which computer it runs on".to_owned(),
            ..HostGpus::default()
        };
        let err = h
            .mgr
            .export_compose_on(&["amd-miner".to_owned()], "amd64", None, &unknown)
            .unwrap_err();
        assert_eq!(
            err,
            "AMD Miner needs an AMD GPU, which a compose file passes in by this computer's render node, and CashPilotClub could not tell which one (the container runtime did not say which computer it runs on). So it has no compose export. Deploy it from the dashboard"
        );

        // A conclusive read without the vendor refuses too.
        let intel_only = HostGpus {
            conclusive: true,
            vendors: [(
                "intel".to_owned(),
                cashpilot_docker_engine::GpuVendorInfo {
                    pci_count: 1,
                    render_nodes: vec!["/dev/dri/renderD128".to_owned()],
                },
            )]
            .into_iter()
            .collect(),
            ..HostGpus::default()
        };
        let err = h
            .mgr
            .export_compose_on(&["amd-miner".to_owned()], "amd64", None, &intel_only)
            .unwrap_err();
        assert!(
            err.contains(
                "(This computer has no AMD GPU CashPilotClub can pass in (it sees: Intel))"
            ),
            "{err}"
        );
    }

    /// B11 through the daemon the runtime reaches: the fake runtime is not this
    /// computer's own kernel, so an AMD entry is refused and NVIDIA still exports.
    #[tokio::test]
    async fn b11_export_compose_asks_the_daemon() {
        let h = gpu_harness();
        let err = h
            .mgr
            .export_compose(&["amd-miner".to_owned()], "amd64", None)
            .await
            .unwrap_err();
        assert!(
            err.starts_with("AMD Miner needs an AMD GPU")
                && err.contains("So it has no compose export"),
            "{err}"
        );
        let yaml = h
            .mgr
            .export_compose(&["nvidia-miner".to_owned()], "amd64", None)
            .await
            .unwrap();
        assert!(yaml.contains("- driver: nvidia"), "{yaml}");
    }

    /// Another process writes for a long time. The refresh ends in its own time, holds the services
    /// until its write has ended, and changes all rows or none.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refresh_ends_in_its_time_with_all_rows_or_none() {
        let h = setup_harness();
        let vals = BTreeMap::from([("PAWNS_EMAIL".to_owned(), "user@example.com".to_owned())]);
        h.mgr
            .deploy_service("pawns", &vals, DeployOptions::default())
            .await
            .unwrap();
        lifecycle::update_deployment_status(&h.app, "pawns", "old").unwrap();
        lifecycle::upsert_deployment(&h.app, "gone", "id", "n", "i", "old", "docker", "", 1)
            .unwrap();
        let rows = || {
            let all = lifecycle::list_deployments(&h.app).unwrap();
            let all = all.into_iter().map(|d| (d.slug, d.status));
            all.collect::<BTreeMap<_, _>>()
        };
        let before = rows();
        let file = h
            .app
            .with_store(|s| s.connection().path().unwrap().to_owned());
        let other = rusqlite::Connection::open(file.unwrap()).unwrap();
        let refresh = async |millis| {
            let began = std::time::Instant::now();
            let until = tokio::time::Instant::now() + Duration::from_millis(millis);
            h.mgr.refresh_held(until).await.unwrap();
            began.elapsed()
        };

        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (mgr, held) = (
            Arc::clone(&h.mgr),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        );
        let now = std::sync::atomic::Ordering::SeqCst;
        let seen = Arc::clone(&held);
        let look = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            seen.store(mgr.locker().try_lock("pawns").is_err(), now);
        });
        let took = refresh(1500).await;
        look.join().unwrap();
        assert!(took < Duration::from_secs(10), "{took:?}");
        assert!(held.load(now), "free while it still wrote");
        assert_eq!(rows(), before);
        other.execute_batch("ROLLBACK").unwrap();

        // One row of two cannot be saved.
        let refuse = "CREATE TRIGGER t BEFORE UPDATE ON deployments WHEN new.slug = 'pawns'
                      BEGIN SELECT RAISE(ABORT, 'refused by the test'); END";
        other.execute_batch(refuse).unwrap();
        refresh(30_000).await;
        assert_eq!(rows(), before);
        other.execute_batch("DROP TRIGGER t").unwrap();

        // No time is left.
        refresh(0).await;
        assert_eq!(rows(), before);
        refresh(30_000).await;
        assert_eq!(rows()["gone"], "missing");
        assert_ne!(rows()["pawns"], "old");
    }

    /// What the row of a service that runs would say it uses.
    fn figures(h: &TestHarness, slug: &str) -> (Option<f64>, Option<f64>) {
        let mut row = [DeploymentRecord {
            slug: slug.to_owned(),
            status: "running".to_owned(),
            ..DeploymentRecord::default()
        }];
        h.app.fill_usage(&mut row);
        (row[0].cpu_percent, row[0].memory_mb)
    }

    async fn pawns_runs(h: &TestHarness) {
        let vals = BTreeMap::from([("PAWNS_EMAIL".to_owned(), "user@example.com".to_owned())]);
        let done = h
            .mgr
            .deploy_service("pawns", &vals, DeployOptions::default());
        done.await.unwrap();
    }

    /// The figures are in the state and in the answer of a refresh, and not known is not zero.
    #[tokio::test]
    async fn a_row_says_what_its_service_uses_or_that_nobody_knows() {
        let h = setup_harness();
        pawns_runs(&h).await;
        let rows = async || {
            let refreshed = h.mgr.refresh_deployments().await.unwrap();
            let state = h.app.get_app_state().await.unwrap().deployments;
            [refreshed, state].map(|rows| {
                let row = serde_json::to_value(&rows[0]).unwrap();
                (row["cpuPercent"].clone(), row["memoryMb"].clone())
            })
        };
        let null = serde_json::Value::Null;
        assert_eq!(rows().await, [(); 2].map(|()| (null.clone(), null.clone())));

        h.runtime.set_usage("pawns", 1, Some(28.5), None);
        let known = (serde_json::json!(28.5), null);
        assert_eq!(rows().await, [known.clone(), known]);
        let stored = lifecycle::get_deployment(&h.app, "pawns").unwrap().unwrap();
        assert_eq!((stored.cpu_percent, stored.memory_mb), (None, None));

        // It is not running, whatever was noted.
        let mut stopped = [DeploymentRecord {
            status: "exited".to_owned(),
            ..stored
        }];
        h.app.fill_usage(&mut stopped);
        assert_eq!(stopped[0].cpu_percent, None);
    }

    /// No figure is shown for a container that it is not of.
    #[tokio::test]
    async fn a_change_of_a_service_forgets_what_it_used() {
        let h = setup_harness();
        pawns_runs(&h).await;
        let noted = (Some(1.5), Some(20.0));
        let note = || h.app.note_usage("pawns", noted.0, noted.1);

        h.runtime.set_usage("pawns", 1, noted.0, noted.1);
        h.mgr.refresh_deployments().await.unwrap();
        assert_eq!(figures(&h, "pawns"), noted, "the same container");
        h.runtime.set_usage("pawns", 1, None, None);
        h.mgr.refresh_deployments().await.unwrap();
        assert_eq!(figures(&h, "pawns"), (None, None), "not read this time");
        note();
        h.mgr.stop_service("pawns").await.unwrap();
        assert_eq!(figures(&h, "pawns"), (None, None), "stop");
        note();
        h.mgr.start_service("pawns").await.unwrap();
        assert_eq!(figures(&h, "pawns"), (None, None), "start");
        note();
        h.mgr.restart_service("pawns").await.unwrap();
        assert_eq!(figures(&h, "pawns"), (None, None), "restart");
        note();
        pawns_runs(&h).await;
        assert_eq!(figures(&h, "pawns"), (None, None), "deploy");

        // Its row is written again.
        let row = |id: &str, status: &str| {
            let app = &h.app;
            lifecycle::upsert_deployment(app, "pawns", id, "n", "i", status, "docker", "", 1)
                .unwrap();
        };
        row("older", "running");
        note();
        row("older", "running");
        assert_eq!(figures(&h, "pawns"), noted, "the same one runs on");
        row("older", "exited");
        assert_eq!(figures(&h, "pawns"), (None, None), "it ended");
        note();
        row("newer", "running");
        assert_eq!(figures(&h, "pawns"), (None, None), "another one");

        // Somebody made it again outside the app.
        note();
        h.mgr.refresh_deployments().await.unwrap();
        assert_eq!(figures(&h, "pawns"), (None, None), "another container");
        note();
        h.runtime.vanish("pawns", 1);
        h.mgr.refresh_deployments().await.unwrap();
        assert_eq!(figures(&h, "pawns"), (None, None), "gone");
        note();
        lifecycle::delete_deployment_record(&h.app, "pawns").unwrap();
        assert_eq!(figures(&h, "pawns"), (None, None), "removed");
    }

    /// A refresh never writes over a removal that holds the service's lock, and still
    /// records a free service (Go manager.go:1320-1456).
    #[tokio::test]
    async fn refresh_does_not_restore_a_slug_held_by_a_removal() {
        let h = setup_harness();
        let mut vals = BTreeMap::new();
        vals.insert("PAWNS_EMAIL".to_owned(), "user@example.com".to_owned());
        h.mgr
            .deploy_service("pawns", &vals, DeployOptions::default())
            .await
            .unwrap();
        lifecycle::delete_deployment_record(&h.app, "pawns").unwrap();
        let tombstones = || -> i64 {
            h.app
                .with_store(|store| {
                    store
                        .connection()
                        .query_row(
                            "SELECT COUNT(*) FROM removed_services WHERE slug = 'pawns'",
                            [],
                            |row| row.get(0),
                        )
                        .unwrap()
                })
                .unwrap()
        };

        let (_held, guard) = h.mgr.locker().try_lock("pawns").unwrap();
        h.mgr.refresh_deployments().await.unwrap();
        assert!(
            lifecycle::get_deployment(&h.app, "pawns")
                .unwrap()
                .is_none()
        );
        assert_eq!(tombstones(), 1);

        drop(guard);
        h.mgr.refresh_deployments().await.unwrap();
        assert!(
            lifecycle::get_deployment(&h.app, "pawns")
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn end_to_end_lifecycle_custom_drift_isolation_updates_and_compose() {
        tokio::time::timeout(Duration::from_secs(15), async {
        let h = setup_harness();

        // S01 & S02
        let list = h.mgr.list_services().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(h.mgr.get_service("pawns").unwrap().name, "Pawns.app");

        // S03 Preflight
        let pre = h
            .mgr
            .preflight_service("pawns", "amd64", None, true)
            .await
            .unwrap();
        assert!(!pre.blocking);
        assert_eq!(pre.verdict, VERDICT_CHECK_YOURSELF);

        // S04 Deploy with 2 copies
        let mut vals = BTreeMap::new();
        vals.insert("PAWNS_EMAIL".to_owned(), "user@example.com".to_owned());
        let dep = h
            .mgr
            .deploy_service(
                "pawns",
                &vals,
                DeployOptions {
                    instances: Some(2),
                    ..DeployOptions::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(dep.slug, "pawns");
        assert_eq!(dep.instances, 2);

        // S11-S15 Stop/Start/Restart primary & copy 2
        h.mgr.stop_service("pawns").await.unwrap();
        h.mgr.start_service("pawns").await.unwrap();
        h.mgr.restart_service("pawns").await.unwrap();
        h.mgr.stop_service_copy("pawns", 2).await.unwrap();
        h.mgr.start_service_copy("pawns", 2).await.unwrap();

        // S18 & S19 Logs
        h.runtime.push_log("pawns", 1, "primary-log");
        h.runtime.push_log("pawns", 2, "copy2-log");
        assert_eq!(h.mgr.get_logs("pawns", 10).await.unwrap(), "primary-log");
        assert_eq!(
            h.mgr.get_copy_logs("pawns", 2, 10).await.unwrap(),
            "copy2-log"
        );

        // S20 RefreshDeployments
        let refreshed = h.mgr.refresh_deployments().await.unwrap();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].status, "running");

        // S05 Route gate refusal and DeployServiceLeavingRoute
        h.app
            .with_store_mut(|store| {
                store
                    .connection()
                    .execute(
                        "INSERT INTO routes (slug, proxy_id, created_at) VALUES ('pawns', 7, '2026-12-16T00:00:00Z')",
                        [],
                    )
                    .unwrap();
            })
            .unwrap();
        let err = h
            .mgr
            .deploy_service("pawns", &vals, DeployOptions::default())
            .await
            .unwrap_err();
        assert!(err.contains("proxy"));
        h.mgr
            .deploy_service_leaving_route("pawns", &vals, None, Some(1), 7)
            .await
            .unwrap();

        // S24 Drift + IgnoreDrift
        let drifted = vec![ContainerShape {
            slug: "pawns".to_owned(),
            image: "iproyal/pawns-cli:latest".to_owned(),
            cap_drop: vec!["ALL".to_owned()],
            ..ContainerShape::default()
        }];
        let before = h.mgr.container_drift_for_shapes(&drifted).unwrap();
        assert!(before.contains_key("pawns"));
        h.mgr.ignore_drift("pawns").unwrap();
        let after = h.mgr.container_drift_for_shapes(&drifted).unwrap();
        assert!(!after.contains_key("pawns"));

        // S25 EnableIsolation
        let iso = h.mgr.enable_isolation().await.unwrap();
        assert_eq!(iso.moved, vec!["pawns"]);
        assert!(iso.failed.is_empty());
        assert!(h.fence.calls().iter().any(|c| c == "enable"));

        // S28-S31 Image updates
        let saved_iu = h
            .mgr
            .save_image_updates(MODE_AUTO, 3, &BTreeMap::new())
            .unwrap();
        assert_eq!(saved_iu.mode, MODE_AUTO);
        h.no_drift("pawns").await;
        h.runtime.set_digests(
            "iproyal/pawns-cli:latest",
            Some("sha256:old".to_owned()),
            Some("sha256:new".to_owned()),
        );
        let outcomes = h.mgr.run_image_updates(true).await.unwrap();
        assert_eq!(
            outcomes.get("pawns").map(String::as_str),
            Some(RESULT_UPDATED)
        );
        let view = h.mgr.get_image_updates().unwrap();
        assert!(!view.history.is_empty());

        // S31 Background ticker cancels cleanly
        let ticker_cancel = CancellationToken::new();
        let handle = h
            .mgr
            .start_image_updates(Duration::from_secs(60), ticker_cancel.clone());
        ticker_cancel.cancel();
        handle.await.unwrap();

        // S21-S23 Custom services (encrypted at rest, secret masked in view, delete refused if deployed)
        let custom_view = h
            .mgr
            .save_custom_service(
                "",
                &CustomDefinition {
                    name: "My Custom".to_owned(),
                    image: "ghcr.io/example/worker:1.0".to_owned(),
                    env: vec![CustomEnv {
                        key: "SECRET_KEY".to_owned(),
                        value: sample("custom"),
                        secret: true,
                    }],
                    command: String::new(),
                    data_path: "/data".to_owned(),
                    mem_limit: "512m".to_owned(),
                },
            )
            .unwrap();
        assert_eq!(custom_view.slug, "custom-my-custom");
        assert!(custom_view.env[0].value.is_empty());
        assert!(custom_view.env[0].is_set);
        assert_eq!(h.mgr.list_custom_services().unwrap().len(), 1);
        h.mgr
            .delete_custom_service(&custom_view.slug)
            .await
            .unwrap();
        assert!(h.mgr.list_custom_services().unwrap().is_empty());

        // B11 ExportCompose
        let compose_path = h._tmp.path().join("docker-compose.yml");
        let yaml = h
            .mgr
            .export_compose(&["pawns".to_owned()], "amd64", Some(&compose_path))
            .await
            .unwrap();
        assert!(yaml.contains("iproyal/pawns-cli:latest"));
        assert!(compose_path.exists());

        // S16 & S17 PlanServiceRemoval + RemoveService
        let plan = h.mgr.plan_service_removal("pawns").await.unwrap();
        assert_eq!(plan.slug, "pawns");
        h.mgr.remove_service("pawns", false, false).await.unwrap();
        assert!(lifecycle::get_deployment(&h.app, "pawns").unwrap().is_none());
        })
        .await
        .expect("end_to_end test timed out after 15s");
    }

    fn setup_real_catalog_harness() -> TestHarness {
        setup_real_catalog_harness_with(None)
    }

    /// The real catalog, with `wrap` around the fake runtime when a test needs one.
    fn setup_real_catalog_harness_with(
        wrap: Option<&dyn Fn(Arc<FakeContainerRuntime>) -> Arc<dyn ContainerRuntime>>,
    ) -> TestHarness {
        let tmp = tempfile::tempdir().unwrap();
        let services_dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
        assert!(
            services_dir.is_dir(),
            "real catalog directory missing at {}",
            services_dir.display()
        );
        let catalog = Arc::new(Catalog::load(&services_dir).unwrap());
        let runtime = Arc::new(FakeContainerRuntime::default());
        let fence = Arc::new(FakeLanFence::new(FenceStatus::default()));
        let engine_runtime: Arc<dyn ContainerRuntime> = match wrap {
            Some(wrap) => wrap(runtime.clone()),
            None => runtime.clone(),
        };
        let engines = Engines {
            runtime: engine_runtime,
            lan_fence: fence.clone(),
            keychain: Arc::new(FakeKeychain::default()),
            registrar: Arc::new(FakeServiceRegistrar::default()),
            firewall: Arc::new(FakeFirewall::default()),
            pairing: Arc::new(FakePairingEnroller::default()),
            catalog: Arc::new(FakeCatalogProvider::default()),
            scheduler: Arc::new(FakeSchedulerProvider::default()),
            upstream: Arc::new(FakeUpstreamProvider::default()),
        };
        let shown = Arc::new(RecordingEventSink::new());
        let app = Arc::new(DesktopApp::new(engines, shown.clone()));
        let app_dir = tmp.path().join("app");
        app.startup(StartupOptions::new(&app_dir)).unwrap();
        let mgr = Arc::new(ServiceManager::new(Arc::clone(&app), catalog));
        mgr.set_update_gap(Duration::ZERO);
        TestHarness {
            _tmp: tmp,
            app,
            runtime,
            fence,
            mgr,
            shown,
        }
    }

    fn active_fence_status() -> FenceStatus {
        FenceStatus {
            mode: "on".to_owned(),
            setting: "on".to_owned(),
            state: "applied".to_owned(),
            network_id: "fence-net-1".to_owned(),
            ..FenceStatus::default()
        }
    }

    #[test]
    fn m10_all_78_real_catalog_fingerprints_match_go_golden_fixture() {
        let h = setup_real_catalog_harness();
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/go_shape_fingerprints.txt");
        let content = std::fs::read_to_string(&fixture_path)
            .expect("Go golden fingerprint fixture must exist");
        let mut checked = 0usize;
        let mut mismatches = Vec::new();
        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (slug, expected_go) = line
                .split_once(' ')
                .expect("fixture line must be '<slug> <16-hex>'");
            let svc = h
                .mgr
                .get_service(slug)
                .unwrap_or_else(|e| panic!("missing real catalog service {slug}: {e}"));
            let actual = shape_fingerprint(&svc.docker);
            if actual != expected_go {
                mismatches.push(format!("{slug}: go={expected_go} rust={actual}"));
            }
            checked += 1;
        }
        assert_eq!(checked, 78, "expected all 78 real catalog services");
        assert!(
            mismatches.is_empty(),
            "Go ShapeFingerprint mismatches ({}/78):\n{}",
            mismatches.len(),
            mismatches.join("\n")
        );
    }

    #[tokio::test]
    async fn c1_and_n1_real_mysterium_fence_gate_and_critical_volume_guard() {
        let h = setup_real_catalog_harness();
        // Verify critical_volumes_for parses the real YAML list in services/bandwidth/mysterium.yml:99-103.
        let crit = h
            .mgr
            .critical_volumes_for("mysterium")
            .expect("mysterium must exist in real catalog");
        assert!(
            crit.contains_key("/var/lib/mysterium-node"),
            "expected /var/lib/mysterium-node in critical volumes, got {crit:?}"
        );

        // N1: Deploying Mysterium while the LAN fence is inactive MUST be refused (Go runtime.go:1813-1831).
        let fence_err = h
            .mgr
            .deploy_service("mysterium", &BTreeMap::new(), DeployOptions::default())
            .await
            .unwrap_err();
        assert!(
            fence_err.contains("fence"),
            "expected LAN fence refusal for Mysterium when fence is off, got: {fence_err}"
        );

        // Enable LAN fence, then Mysterium deploys onto cashpilot-isolated.
        h.fence.enable(CancellationToken::new()).await.unwrap();
        h.mgr
            .deploy_service("mysterium", &BTreeMap::new(), DeployOptions::default())
            .await
            .unwrap();
        let plan = h.mgr.plan_service_removal("mysterium").await.unwrap();
        assert!(
            plan.has_critical(),
            "mysterium removal plan must mark /var/lib/mysterium-node critical: {plan:?}"
        );

        // Refusing delete_data=true without allow_critical keeps the container & keystore intact.
        let stops = h.mgr.user_stops_of("mysterium", 1);
        let before = h.runtime.calls().len();
        let err = h
            .mgr
            .remove_service("mysterium", true, false)
            .await
            .unwrap_err();
        assert!(
            err.contains("cannot be recovered"),
            "expected critical-volume refusal, got: {err}"
        );
        assert!(
            lifecycle::get_deployment(&h.app, "mysterium")
                .unwrap()
                .is_some(),
            "refused removal must not delete the deployment record"
        );
        // It was refused before anything was noted, so it is no stop by the user.
        let calls = h.runtime.calls().split_off(before);
        assert!(!calls.iter().any(|c| c.contains("not_wanted")), "{calls:?}");
        assert_eq!(h.mgr.user_stops_of("mysterium", 1), stops);
    }

    #[test]
    fn c2_real_swarm_bee_and_sia_hostd_preserve_loopback_host_ip() {
        let h = setup_real_catalog_harness();
        let host_gpus = HostGpus::default();

        // services/storage/swarm-bee.yml: 127.0.0.1:1633:1633 + 1634:1634/tcp + 1634:1634/udp
        let bee = h.mgr.get_service("swarm-bee").unwrap();
        let bee_spec = build_deploy_spec(
            &bee,
            &bee.docker.image,
            &BTreeMap::new(),
            1,
            &DeployOptions::default(),
            &host_gpus,
            None,
            "off",
            "linux",
        )
        .unwrap();
        let port_1633 = bee_spec
            .ports
            .iter()
            .find(|p| p.container_port == 1633)
            .expect("swarm-bee must expose port 1633");
        assert_eq!(
            port_1633.host_ip, "127.0.0.1",
            "swarm-bee debug API 1633 must stay bound to 127.0.0.1"
        );
        let port_1634 = bee_spec
            .ports
            .iter()
            .find(|p| p.container_port == 1634)
            .expect("swarm-bee must expose port 1634");
        assert_eq!(port_1634.host_ip, "");

        // services/storage/sia-hostd.yml: 127.0.0.1:9980:9980
        let sia = h.mgr.get_service("sia-hostd").unwrap();
        let sia_spec = build_deploy_spec(
            &sia,
            &sia.docker.image,
            &BTreeMap::new(),
            1,
            &DeployOptions::default(),
            &host_gpus,
            None,
            "off",
            "linux",
        )
        .unwrap();
        let port_9980 = sia_spec
            .ports
            .iter()
            .find(|p| p.container_port == 9980)
            .expect("sia-hostd must expose port 9980");
        assert_eq!(
            port_9980.host_ip, "127.0.0.1",
            "sia-hostd UI 9980 must stay bound to 127.0.0.1"
        );
    }

    #[test]
    fn n1_n2_n3_n4_n5_real_catalog_mysterium_honeygain_storj_proxylite_sia_onocoy() {
        let h = setup_real_catalog_harness();
        let host_gpus = HostGpus::default();

        // N1 + N3 + M1 + M12: Mysterium requires active fence, gets cashpilot-isolated,
        // restart=no, runtime=runc, ui_port 4449 on 127.0.0.1, and 30 UDP ports 23000..=23029.
        let myst = h.mgr.get_service("mysterium").unwrap();
        assert!(myst.docker.fence_gated);
        let myst_env = deploy_rules::build_and_validate_env(
            &myst,
            &BTreeMap::new(),
            &BTreeMap::new(),
            "test-host",
        )
        .unwrap();
        assert!(
            build_deploy_spec(
                &myst,
                &myst.docker.image,
                &myst_env,
                1,
                &DeployOptions::default(),
                &host_gpus,
                None,
                "off",
                "linux",
            )
            .is_err(),
            "mysterium must be refused when LAN fence is off"
        );
        let myst_spec = build_deploy_spec(
            &myst,
            &myst.docker.image,
            &myst_env,
            1,
            &DeployOptions::default(),
            &host_gpus,
            Some(deploy_rules::FENCE_NETWORK),
            "on",
            "linux",
        )
        .unwrap();
        assert_eq!(myst_spec.restart_policy.as_deref(), Some("no"));
        assert_eq!(
            myst_spec.network.as_deref(),
            Some(deploy_rules::FENCE_NETWORK)
        );
        assert_eq!(
            myst_spec.labels.get(LABEL_FENCE_GATED).map(String::as_str),
            Some("true")
        );
        assert_eq!(
            myst_spec.labels.get(LABEL_RUNTIME_HINT).map(String::as_str),
            Some("runc")
        );
        assert!(
            myst_spec.ports.iter().any(|p| p.container_port == 4449
                && p.host_ip == "127.0.0.1"
                && p.protocol == "tcp"),
            "mysterium must publish ui_port 4449 on 127.0.0.1"
        );
        let udp_count = myst_spec
            .ports
            .iter()
            .filter(|p| p.protocol == "udp" && (23000..=23029).contains(&p.container_port))
            .count();
        assert_eq!(
            udp_count, 30,
            "mysterium must publish 30 UDP ports 23000:23029"
        );

        // M12: Mysterium cannot be exported to Compose.
        let compose_err = h
            .mgr
            .export_compose_on(
                &["mysterium".to_owned()],
                "amd64",
                None,
                &HostGpus::default(),
            )
            .unwrap_err();
        assert!(compose_err.contains("LAN fence"), "{compose_err}");

        // N2 (CWE-78): Honeygain password containing space and quote stays a SINGLE argv element.
        let hg = h.mgr.get_service("honeygain").unwrap();
        let mut hg_sub = BTreeMap::new();
        hg_sub.insert("HONEYGAIN_EMAIL".to_owned(), "alice@example.com".to_owned());
        hg_sub.insert("HONEYGAIN_PASSWORD".to_owned(), argv_probe());
        let hg_env =
            deploy_rules::build_and_validate_env(&hg, &BTreeMap::new(), &hg_sub, "test-host")
                .unwrap();
        let hg_spec = build_deploy_spec(
            &hg,
            &hg.docker.image,
            &hg_env,
            1,
            &DeployOptions::default(),
            &host_gpus,
            None,
            "off",
            "linux",
        )
        .unwrap();
        assert!(
            hg_spec.command.iter().any(|a| *a == argv_probe()),
            "password with space and quote must stay a single argv element: {:?}",
            hg_spec.command
        );

        // N3 + M12: Storj carries stop_timeout=300 and entrypoint, and Compose does not emit ${IDENTITY_DIR} under volumes:.
        let storj = h.mgr.get_service("storj").unwrap();
        assert_eq!(storj.docker.stop_timeout_seconds(), 300);
        assert!(!storj.docker.entrypoint.is_empty());
        let storj_spec = build_deploy_spec(
            &storj,
            &storj.docker.image,
            &BTreeMap::new(),
            1,
            &DeployOptions::default(),
            &host_gpus,
            None,
            "off",
            "linux",
        )
        .unwrap();
        assert_eq!(storj_spec.stop_timeout_secs, Some(300));
        assert!(storj_spec.labels.contains_key(LABEL_ENTRYPOINT_HINT));
        let storj_yaml = h
            .mgr
            .export_compose_on(&["storj".to_owned()], "amd64", None, &HostGpus::default())
            .unwrap();
        assert!(storj_yaml.contains("stop_grace_period: 300s"));
        assert!(storj_yaml.contains("entrypoint:"));
        assert!(
            !storj_yaml.contains("\nvolumes:\n  ${IDENTITY_DIR}:"),
            "Compose must not emit ${{IDENTITY_DIR}} as a top-level named volume"
        );

        // N4: proxylite sets init: false -> disable_init hint set, Compose omits init: true.
        let proxylite = h.mgr.get_service("proxylite").unwrap();
        assert!(proxylite.docker.disables_init());
        let pl_spec = build_deploy_spec(
            &proxylite,
            &proxylite.docker.image,
            &BTreeMap::new(),
            1,
            &DeployOptions::default(),
            &host_gpus,
            None,
            "off",
            "linux",
        )
        .unwrap();
        assert_eq!(
            pl_spec
                .labels
                .get(LABEL_DISABLE_INIT_HINT)
                .map(String::as_str),
            Some("true")
        );
        let pl_yaml = h
            .mgr
            .export_compose_on(
                &["proxylite".to_owned()],
                "amd64",
                None,
                &HostGpus::default(),
            )
            .unwrap();
        assert!(
            !pl_yaml.contains("init: true"),
            "proxylite Compose export must omit init: true"
        );

        // N5: sia-hostd skips HOSTD_WALLET_SEED (seed_file) and filters out orphaned keys.
        let sia = h.mgr.get_service("sia-hostd").unwrap();
        let mut sia_in = BTreeMap::new();
        sia_in.insert("HOSTD_API_PASSWORD".to_owned(), sample("hostd"));
        sia_in.insert("SIA_STORAGE_DIR".to_owned(), "/mnt/sia".to_owned());
        sia_in.insert("HOSTD_WALLET_SEED".to_owned(), sample("seed"));
        sia_in.insert("ORPHAN_LEGACY_KEY".to_owned(), "should-not-leak".to_owned());
        let sia_env =
            deploy_rules::build_and_validate_env(&sia, &BTreeMap::new(), &sia_in, "test-host")
                .unwrap();
        assert!(!sia_env.contains_key("HOSTD_WALLET_SEED"));
        assert!(!sia_env.contains_key("ORPHAN_LEGACY_KEY"));
        assert_eq!(
            sia_env.get("HOSTD_API_PASSWORD").map(String::as_str),
            Some(sample("hostd").as_str())
        );

        // N3: onocoy serial device mapping.
        let onocoy = h.mgr.get_service("onocoy").unwrap();
        let mut ono_env = BTreeMap::new();
        ono_env.insert("SERIAL_DEVICE".to_owned(), "/dev/ttyUSB0".to_owned());
        let ono_spec = build_deploy_spec(
            &onocoy,
            &onocoy.docker.image,
            &ono_env,
            1,
            &DeployOptions::default(),
            &host_gpus,
            None,
            "off",
            "linux",
        )
        .unwrap();
        assert!(
            ono_spec
                .devices
                .contains(&"/dev/ttyUSB0:/dev/ttyUSB0:rw".to_owned())
        );
        ono_env.insert("SERIAL_DEVICE".to_owned(), "/dev/sda".to_owned());
        assert!(
            build_deploy_spec(
                &onocoy,
                &onocoy.docker.image,
                &ono_env,
                1,
                &DeployOptions::default(),
                &host_gpus,
                None,
                "off",
                "linux",
            )
            .is_err()
        );
    }

    #[test]
    fn n9_copy_rules_runs_once_per_copy_volumes_and_per_device_id() {
        let h = setup_real_catalog_harness();
        // Bitping has shared volumes without volume_per_copy -> runsOnce blocks copy 2.
        let bitping = h.mgr.get_service("bitping").unwrap();
        assert!(!bitping.docker.per_copy_volumes());

        // ProxyRack has 64-hex per_device UUID -> copy 2 derives a distinct 64-hex UUID via SHAKE-256.
        let pr = h.mgr.get_service("proxyrack").unwrap();
        let orig_uuid = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mut env = BTreeMap::new();
        env.insert("UUID".to_owned(), orig_uuid.to_owned());
        deploy_rules::apply_copy_env(&pr, &mut env, 2).unwrap();
        let derived = env.get("UUID").unwrap();
        assert_eq!(derived.len(), 64);
        assert_ne!(derived, orig_uuid);

        // EarnApp's sdk-node-... per_device UUID cannot be derived as pure hex -> refused like Go.
        let earnapp = h.mgr.get_service("earnapp").unwrap();
        let mut ea_env = BTreeMap::new();
        ea_env.insert(
            "EARNAPP_UUID".to_owned(),
            "sdk-node-0123456789abcdef0123456789abcdef".to_owned(),
        );
        assert!(deploy_rules::apply_copy_env(&earnapp, &mut ea_env, 2).is_err());

        // Honeygain has {hostname} default on HONEYGAIN_DEVICE_NAME -> copy 2 appends -2 even when overridden.
        let hg = h.mgr.get_service("honeygain").unwrap();
        let mut hg_env = BTreeMap::new();
        hg_env.insert(
            "HONEYGAIN_DEVICE_NAME".to_owned(),
            "my-custom-box".to_owned(),
        );
        deploy_rules::apply_copy_env(&hg, &mut hg_env, 2).unwrap();
        assert_eq!(
            hg_env.get("HONEYGAIN_DEVICE_NAME").map(String::as_str),
            Some("my-custom-box-2")
        );
    }

    #[test]
    fn m7_amd_rocm_and_nvidia_gpu_wiring_in_deploy_spec() {
        let mut svc = ServiceRecord {
            slug: "gpu-miner".to_owned(),
            name: "GPU Miner".to_owned(),
            category: "compute".to_owned(),
            status: "active".to_owned(),
            description: String::new(),
            short_description: String::new(),
            custom: false,
            docker: cashpilot_docker_engine::CatalogDockerSpec {
                image: "example/miner:1.0".to_owned(),
                gpu: Some(cashpilot_docker_engine::GpuGrant {
                    vendor: "nvidia".to_owned(),
                    count: None,
                    rocm: None,
                }),
                ..Default::default()
            },
            raw: serde_json::json!({}),
        };

        // NVIDIA default count is 1 (not all).
        let spec = build_deploy_spec(
            &svc,
            &svc.docker.image,
            &BTreeMap::new(),
            1,
            &DeployOptions::default(),
            &HostGpus::default(),
            None,
            "off",
            "linux",
        )
        .unwrap();
        assert_eq!(spec.gpus, vec!["nvidia:1"]);

        // Secondary copy with GPU is refused.
        let err = build_deploy_spec(
            &svc,
            &svc.docker.image,
            &BTreeMap::new(),
            2,
            &DeployOptions::default(),
            &HostGpus::default(),
            None,
            "off",
            "linux",
        )
        .unwrap_err();
        assert!(err.contains("primary"));

        // AMD ROCm wires first render node + /dev/kfd into spec.devices (not all render nodes unless count=all).
        svc.docker.gpu = Some(cashpilot_docker_engine::GpuGrant {
            vendor: "amd".to_owned(),
            count: None,
            rocm: Some(true),
        });
        let mut vendors = BTreeMap::new();
        vendors.insert(
            "amd".to_owned(),
            cashpilot_docker_engine::GpuVendorInfo {
                pci_count: 2,
                render_nodes: vec![
                    "/dev/dri/renderD128".to_owned(),
                    "/dev/dri/renderD129".to_owned(),
                ],
            },
        );
        let amd_host = HostGpus {
            conclusive: true,
            reason: String::new(),
            vendors,
            kfd: true,
        };
        let amd_spec = build_deploy_spec(
            &svc,
            &svc.docker.image,
            &BTreeMap::new(),
            1,
            &DeployOptions::default(),
            &amd_host,
            None,
            "off",
            "linux",
        )
        .unwrap();
        assert_eq!(amd_spec.devices, vec!["/dev/dri/renderD128", "/dev/kfd"]);
    }

    #[tokio::test]
    async fn m14_corrupt_config_fails_closed_for_deploy_start_and_updates() {
        let h = setup_harness();
        let app_dir = image_updates::app_dir_of(&h.app).unwrap();
        std::fs::write(app_dir.join("config.json"), "{corrupt json").unwrap();

        let mut vals = BTreeMap::new();
        vals.insert("PAWNS_EMAIL".to_owned(), "user@example.com".to_owned());
        assert!(
            h.mgr
                .deploy_service("pawns", &vals, DeployOptions::default())
                .await
                .is_err(),
            "deploy_service must fail closed on corrupt config.json"
        );
        assert!(
            h.mgr.start_service("pawns").await.is_err(),
            "start_service must fail closed on corrupt config.json"
        );
        assert!(
            h.mgr.restart_service("pawns").await.is_err(),
            "restart_service must fail closed on corrupt config.json"
        );
        assert!(
            h.mgr.run_image_updates(true).await.is_err(),
            "run_image_updates must fail closed on corrupt config.json"
        );
    }

    #[test]
    fn custom_service_secret_is_encrypted_at_rest_in_sqlite() {
        let h = setup_harness();
        let secret = &sample("custom-token");
        let view = h
            .mgr
            .save_custom_service(
                "",
                &CustomDefinition {
                    name: "Secret Worker".to_owned(),
                    image: "ghcr.io/example/worker:1.0".to_owned(),
                    env: vec![CustomEnv {
                        key: "API_TOKEN".to_owned(),
                        value: secret.to_owned(),
                        secret: true,
                    }],
                    command: String::new(),
                    data_path: String::new(),
                    mem_limit: "512m".to_owned(),
                },
            )
            .unwrap();
        assert!(view.env[0].value.is_empty());
        assert!(view.env[0].is_set);

        let raw_rows: Vec<String> = h
            .app
            .with_store(|store| {
                let mut stmt = store
                    .connection()
                    .prepare("SELECT value FROM custom_services WHERE slug = ?1")
                    .unwrap();
                stmt.query_map([&view.slug], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap()
            })
            .unwrap();
        assert_eq!(raw_rows.len(), 1);
        assert!(
            !raw_rows[0].contains(secret),
            "secret must be encrypted at rest in SQLite custom_services.value"
        );
    }

    fn sia_values() -> BTreeMap<String, String> {
        let mut v = BTreeMap::new();
        v.insert("HOSTD_API_PASSWORD".to_owned(), sample("hostd"));
        v.insert("SIA_STORAGE_DIR".to_owned(), "/mnt/sia".to_owned());
        v
    }

    /// Go `saveLocalDeployCredentials` (`app_credentials.go:153-168`): a deploy saves its
    /// form only when no explicit save came after it began. An explicit save made while
    /// a deploy runs is kept; with no such save, the deploy's form is stored.
    #[tokio::test]
    async fn an_explicit_save_during_a_deploy_is_kept() {
        let h = setup_real_catalog_harness();
        let dir = |v: &str| {
            let mut values = sia_values();
            values.insert("SIA_STORAGE_DIR".to_owned(), v.to_owned());
            values
        };
        let stored = |h: &TestHarness| {
            h.app.get_credentials("sia-hostd").unwrap()["SIA_STORAGE_DIR"].clone()
        };

        h.mgr
            .deploy_service("sia-hostd", &dir("/mnt/first"), DeployOptions::default())
            .await
            .unwrap();
        assert_eq!(stored(&h), "/mnt/first");

        // The explicit save lands after this deploy read its start count, as the
        // earnings side saves: under the shared lock, counting the save.
        let app = h.app.clone();
        *h.mgr.before_deploy_save.lock().unwrap() = Some(Box::new(move || {
            let mut saves = app.lock_explicit_credential_saves().unwrap();
            app.save_credentials("sia-hostd", &dir("/mnt/explicit"))
                .unwrap();
            *saves.entry("sia-hostd".to_owned()).or_insert(0) += 1;
        }));
        h.mgr
            .deploy_service("sia-hostd", &dir("/mnt/stale"), DeployOptions::default())
            .await
            .unwrap();
        assert_eq!(stored(&h), "/mnt/explicit");

        // The next deploy starts after that save, so its form is stored again.
        *h.mgr.before_deploy_save.lock().unwrap() = None;
        h.mgr
            .deploy_service("sia-hostd", &dir("/mnt/later"), DeployOptions::default())
            .await
            .unwrap();
        assert_eq!(stored(&h), "/mnt/later");
    }

    /// R3-2 (Go services/wallet.go:40-54, app_credentials.go:121-124): the real sia-hostd
    /// entry keeps its seed in a file, so a typed seed is never stored, the keep key is the
    /// seed key, and a redeploy with the form's values keeps a legacy stored seed.
    #[tokio::test]
    async fn r3_2_real_sia_hostd_seed_is_never_stored_and_legacy_seed_is_kept() {
        let h = setup_real_catalog_harness();
        let legacy = "legacy seed words that may be the only copy".to_owned();
        let mut stored = sia_values();
        stored.insert("HOSTD_WALLET_SEED".to_owned(), legacy.clone());
        h.app.save_credentials("sia-hostd", &stored).unwrap();

        // The form sends no seed: the stored one survives the save.
        h.mgr
            .deploy_service("sia-hostd", &sia_values(), DeployOptions::default())
            .await
            .unwrap();
        let after = h.app.get_credentials("sia-hostd").unwrap();
        assert_eq!(after.get("HOSTD_WALLET_SEED"), Some(&legacy));

        // A typed seed is dropped from what is saved, and the stored one is kept.
        let mut typed = sia_values();
        typed.insert("HOSTD_WALLET_SEED".to_owned(), "typed seed".to_owned());
        h.mgr
            .deploy_service("sia-hostd", &typed, DeployOptions::default())
            .await
            .unwrap();
        let after = h.app.get_credentials("sia-hostd").unwrap();
        assert_eq!(after.get("HOSTD_WALLET_SEED"), Some(&legacy));
        assert_eq!(
            after.get("HOSTD_API_PASSWORD").map(String::as_str),
            Some(sample("hostd").as_str())
        );

        // The container gets no seed variable; the engine gets the stored seed in its
        // reserved key and the seed_file hint.
        let details = h
            .runtime
            .inspect("sia-hostd", 1, CancellationToken::new())
            .await
            .unwrap();
        assert!(!details.env_keys.contains(&"HOSTD_WALLET_SEED".to_owned()));
        assert!(details.env_keys.contains(&ENV_WALLET_STORED.to_owned()));
        let hint: cashpilot_docker_engine::SeedFileHint =
            serde_json::from_str(&details.labels[LABEL_SEED_FILE_HINT]).unwrap();
        assert_eq!(hint.path, "/data/hostd.yml");
        assert_eq!(hint.key, "recoveryPhrase");
        assert_eq!(hint.env_key, "HOSTD_WALLET_SEED");

        // Go CheckWalletRequest: an import needs a valid phrase.
        let err = h
            .mgr
            .deploy_service(
                "sia-hostd",
                &sia_values(),
                DeployOptions {
                    wallet_mode: "import".to_owned(),
                    wallet_phrase: "not a phrase".to_owned(),
                    ..DeployOptions::default()
                },
            )
            .await
            .unwrap_err();
        assert!(err.contains("12 words"), "{err}");
        let opts = DeployOptions {
            wallet_mode: "import".to_owned(),
            wallet_phrase: sample("phrase"),
            ..DeployOptions::default()
        };
        assert!(!format!("{opts:?}").contains(&sample("phrase")));
    }

    /// R3-5 (Go compose.go:169-187, 450-456): the real sia-hostd export never asks for the
    /// seed as a variable and says where it goes.
    #[test]
    fn r3_5_real_sia_hostd_compose_skips_seed_and_adds_note() {
        let h = setup_real_catalog_harness();
        let yaml = h
            .mgr
            .export_compose_on(
                &["sia-hostd".to_owned()],
                "amd64",
                None,
                &HostGpus::default(),
            )
            .unwrap();
        assert!(!yaml.contains("HOSTD_WALLET_SEED"), "{yaml}");
        assert!(yaml.contains(
            "# cashpilot-sia-hostd reads its wallet seed phrase from /data/hostd.yml, in its"
        ));
        assert!(yaml.contains("--log-driver none ghcr.io/siafoundation/hostd"));
        assert!(yaml.contains(" seed\n"));
        assert!(
            yaml.contains("# then put the line `recoveryPhrase: <the words>` in hostd.yml in that")
        );
        assert!(yaml.contains("HOSTD_API_PASSWORD"));
    }

    /// R3-4 (Go networkForDeploy, lanfence.go:1045-1072): with isolation on and a fence that
    /// cannot be applied, the real honeygain entry is refused before any container is touched.
    #[tokio::test]
    async fn r3_4_real_honeygain_refused_when_fence_on_but_not_applied() {
        let h = setup_real_catalog_harness();
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        let deploys = |h: &TestHarness| {
            h.runtime
                .calls()
                .iter()
                .filter(|c| c.starts_with("deploy:honeygain"))
                .count()
        };

        h.fence.set_status(FenceStatus {
            mode: "on".to_owned(),
            setting: "on".to_owned(),
            state: "failed".to_owned(),
            backend: "nft".to_owned(),
            error: "nft rejected the ruleset".to_owned(),
            ..FenceStatus::default()
        });
        let err = h
            .mgr
            .deploy_service("honeygain", &vals, DeployOptions::default())
            .await
            .unwrap_err();
        // The words are the fence's own, and they are said once.
        let why = err.matches("nft rejected the ruleset").count();
        assert_eq!(why, 1, "{err}");
        assert!(
            err.contains("The running container was not touched"),
            "{err}"
        );
        assert!(h.fence.calls().iter().any(|c| c == "reconcile"));
        assert_eq!(deploys(&h), 0);

        // Isolation set to on with no fence on this build: refused too.
        h.fence.set_status(FenceStatus {
            mode: String::new(),
            setting: "on".to_owned(),
            state: "n/a".to_owned(),
            ..FenceStatus::default()
        });
        assert!(
            h.mgr
                .deploy_service("honeygain", &vals, DeployOptions::default())
                .await
                .is_err()
        );
        // Podman with isolation on.
        h.fence.set_status(FenceStatus {
            mode: "unsupported".to_owned(),
            setting: "on".to_owned(),
            ..FenceStatus::default()
        });
        let err = h
            .mgr
            .deploy_service("honeygain", &vals, DeployOptions::default())
            .await
            .unwrap_err();
        assert!(err.contains("LAN isolation is set to on"), "{err}");
        assert_eq!(deploys(&h), 0);

        // Applied: the earner joins the fenced network with public DNS from the engine.
        h.fence.set_status(active_fence_status());
        h.mgr
            .deploy_service("honeygain", &vals, DeployOptions::default())
            .await
            .unwrap();
        let details = h
            .runtime
            .inspect("honeygain", 1, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            details.networks,
            vec![deploy_rules::FENCE_NETWORK.to_owned()]
        );
        assert_eq!(
            details
                .labels
                .get(LABEL_NETWORK_MODE_HINT)
                .map(String::as_str),
            Some(deploy_rules::FENCE_NETWORK)
        );
    }

    /// R3-3 (Go startGuarded/gatedStartProblem/onlyOnFence, runtime.go:855-940): the real
    /// Mysterium container starts only behind an applied fence and only on the fenced
    /// network alone; one an older version made on the bridge is refused.
    #[tokio::test]
    async fn r3_3_real_mysterium_start_checks_it_sits_on_the_fence_alone() {
        let h = setup_real_catalog_harness();
        let cancel = CancellationToken::new();
        // Not deployed: it cannot be checked, so the start fails closed.
        let err = h.mgr.start_service("mysterium").await.unwrap_err();
        assert!(
            err.contains("could not check cashpilot-mysterium before starting it"),
            "{err}"
        );

        // A Mysterium an older version made on the default bridge, with no gated label.
        let held = cashpilot_desktop_app::HeldSlug::mint_for_test("mysterium");
        let mut old = DeploySpec::default();
        old.slug = "mysterium".to_owned();
        old.image = "mysteriumnetwork/myst:1.0".to_owned();
        h.runtime
            .deploy(&held, &old, ct::open_gate(), &|_| {}, cancel.clone())
            .await
            .unwrap();
        h.fence.set_status(active_fence_status());
        let err = h.mgr.start_service("mysterium").await.unwrap_err();
        assert!(
            err.contains("runs only behind the LAN fence, but Docker did not say which networks it is attached to"),
            "{err}"
        );
        let err = h.mgr.restart_service("mysterium").await.unwrap_err();
        assert!(err.contains("runs only behind the LAN fence"), "{err}");
        assert!(
            !h.runtime
                .calls()
                .iter()
                .any(|c| c.starts_with("start:mysterium") || c.starts_with("restart:mysterium"))
        );

        // With the fence off the gated start is refused whatever the container.
        h.fence.set_status(FenceStatus {
            mode: "off".to_owned(),
            setting: "off".to_owned(),
            ..FenceStatus::default()
        });
        let err = h.mgr.start_service("mysterium").await.unwrap_err();
        assert!(err.contains("LAN isolation is off here"), "{err}");

        // Redeployed behind the fence, it starts.
        h.fence.set_status(active_fence_status());
        h.mgr
            .deploy_service("mysterium", &BTreeMap::new(), DeployOptions::default())
            .await
            .unwrap();
        h.mgr.start_service("mysterium").await.unwrap();
        assert!(h.runtime.calls().iter().any(|c| c == "start:mysterium:1"));
    }

    /// The gate names the filtered network for a gated service only. A fence that does not say
    /// which network it filters starts none.
    #[tokio::test]
    async fn a_gated_start_is_bound_to_the_filtered_network() {
        let h = setup_real_catalog_harness();
        h.fence.set_status(active_fence_status());
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        let none = BTreeMap::new();
        for (slug, vals, bound) in [
            ("honeygain", &vals, None),
            ("mysterium", &none, Some("fence-net-1".to_owned())),
        ] {
            let before = h.runtime.fence_networks().len();
            h.mgr
                .deploy_service(slug, vals, DeployOptions::default())
                .await
                .unwrap();
            h.mgr.start_service(slug).await.unwrap();
            h.mgr.restart_service(slug).await.unwrap();
            let given = h.runtime.fence_networks().split_off(before);
            assert_eq!(given, vec![bound; 3], "{slug}");
        }

        h.fence.set_status(FenceStatus {
            network_id: String::new(),
            ..active_fence_status()
        });
        let before = h.runtime.fence_networks().len();
        let deploy = h
            .mgr
            .deploy_service("mysterium", &none, DeployOptions::default());
        assert!(deploy.await.is_err());
        assert!(h.mgr.start_service("mysterium").await.is_err());
        assert_eq!(h.runtime.fence_networks().len(), before);
    }

    /// The fence attaches a stopped container to a network that was made again, but not while
    /// its service is held. A start by hand lets go of it for one check and tries once more.
    #[tokio::test]
    async fn a_start_refused_for_its_network_is_repaired_once() {
        let h = setup_real_catalog_harness();
        h.fence.set_status(active_fence_status());
        h.mgr
            .deploy_service("mysterium", &BTreeMap::new(), DeployOptions::default())
            .await
            .unwrap();
        let free = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (seen, locker) = (Arc::clone(&free), h.mgr.locker.clone());
        h.fence.set_before_reconcile(move || {
            let is_free = locker.try_lock("mysterium").is_ok();
            seen.lock().unwrap().push(is_free);
        });
        h.runtime.set_off_network(1);
        h.mgr.start_service("mysterium").await.unwrap();
        // The check of the first try, the repair, the check of the second try.
        assert_eq!(*free.lock().unwrap(), [false, true, false]);

        h.runtime.set_off_network(2);
        let err = h.mgr.restart_service("mysterium").await.unwrap_err();
        assert!(
            err.contains("cashpilot-mysterium was not started. not on the filtered network"),
            "{err}"
        );
        assert_eq!(free.lock().unwrap().len(), 6);
    }

    /// While the fence checks, the start has let go of the service. It is one step of the app all
    /// the same, and the app does not close before its end.
    #[tokio::test]
    async fn closing_waits_for_a_start_that_waits_for_the_fence() {
        let h = setup_real_catalog_harness();
        h.fence.set_status(active_fence_status());
        h.mgr
            .deploy_service("mysterium", &BTreeMap::new(), DeployOptions::default())
            .await
            .unwrap();
        let closed = Arc::new(std::sync::Mutex::new(None));
        let (out, locker) = (Arc::clone(&closed), h.mgr.locker.clone());
        let app = Arc::clone(&h.app);
        h.fence.set_before_reconcile(move || {
            // Only the check between the two tries.
            if locker.try_lock("mysterium").is_err() || out.lock().unwrap().is_some() {
                return;
            }
            let app = Arc::clone(&app);
            let closing = std::thread::spawn(move || app.shutdown());
            std::thread::sleep(Duration::from_millis(500));
            *out.lock().unwrap() = Some((closing.is_finished(), closing));
        });
        h.runtime.set_off_network(1);
        h.mgr.start_service("mysterium").await.unwrap_err();
        let (early, closing) = closed.lock().unwrap().take().expect("no repair");
        assert!(!early, "the app closed during the start");
        closing.join().unwrap().unwrap();
    }

    /// S30 (Go imageupdates.UpdateService, imageupdates.go:193-273; imageUpdateBlocker
    /// app_image_updates.go:318-364): with the real catalog, a fence-gated app is skipped
    /// with Go's reason, a build undone before is held and never redeployed, and an image
    /// update deploys the tag the digest pin names (FollowRef).
    #[tokio::test]
    async fn s30_real_catalog_update_service_skips_holds_and_follows_tag() {
        let h = setup_real_catalog_harness();
        h.fence.set_status(active_fence_status());
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        h.mgr
            .deploy_service("honeygain", &vals, DeployOptions::default())
            .await
            .unwrap();
        h.mgr
            .deploy_service("mysterium", &BTreeMap::new(), DeployOptions::default())
            .await
            .unwrap();
        h.mgr
            .save_image_updates(MODE_AUTO, 0, &BTreeMap::new())
            .unwrap();
        h.runtime.set_digests(
            "honeygain/honeygain:0.9.0",
            None,
            Some("sha256:newbuild".to_owned()),
        );
        h.runtime.set_digests(
            "mysteriumnetwork/myst:1.42.0-alpine",
            None,
            Some("sha256:newmyst".to_owned()),
        );

        // honeygain's newer build was undone before: held, no deploy.
        image_updates::record_image_update(
            &h.app,
            "honeygain",
            RESULT_ROLLED_BACK,
            "",
            "sha256:newbuild",
            "",
            "sha256:newbuild",
            "crashed",
        )
        .unwrap();
        h.no_drift("honeygain").await;
        let before = h.runtime.calls().len();
        let outcomes = h.mgr.run_image_updates(true).await.unwrap();
        assert_eq!(
            outcomes.get("honeygain").map(String::as_str),
            Some(RESULT_HELD)
        );
        assert_eq!(
            outcomes.get("mysterium").map(String::as_str),
            Some(RESULT_SKIPPED)
        );
        let view = h.mgr.get_image_updates().unwrap();
        // The page reads it as a date.
        let at = chrono::DateTime::parse_from_rfc3339(&view.history[0].at).unwrap();
        assert!((Local::now().timestamp() - at.timestamp()).abs() < 600);
        let myst = view.history.iter().find(|r| r.slug == "mysterium").unwrap();
        assert!(
            myst.detail.contains("network or GPU rights"),
            "{}",
            myst.detail
        );
        assert!(
            !h.runtime.calls()[before..]
                .iter()
                .any(|c| c.starts_with("deploy:")),
            "a held or skipped app is never redeployed"
        );

        // A newer build than the held one is tried, on the followed tag.
        h.runtime.set_digests(
            "honeygain/honeygain:0.9.0",
            None,
            Some("sha256:newer".to_owned()),
        );
        let outcomes = h.mgr.run_image_updates(true).await.unwrap();
        assert_eq!(
            outcomes.get("honeygain").map(String::as_str),
            Some(RESULT_UPDATED)
        );
        let details = h
            .runtime
            .inspect("honeygain", 1, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(details.image, "honeygain/honeygain:0.9.0");
    }

    /// Two builds are compared by the ID of their image. What nobody knows is not a new build, and
    /// neither is an older one. In "Notify only" nothing is started again.
    #[tokio::test]
    async fn only_a_build_that_is_known_to_be_new_is_an_update() {
        const TAG: &str = "honeygain/honeygain:0.9.0";
        let build = |id: &str, created: &str, digests: &[&str]| LocalImage {
            id: id.to_owned(),
            created: created.to_owned(),
            repo_digests: digests.iter().map(|&d| d.to_owned()).collect(),
        };
        let (old, new) = ("2026-12-01T00:00:00Z", "2026-12-20T00:00:00.5Z");
        let own = "docker.io/honeygain/honeygain@sha256:own";
        let other = "mirror.example/honeygain@sha256:other";
        let timeout = ContainerError::Unavailable("no answer".to_owned());
        let cases = [
            ("gone", "a", Ok(None), build("b", new, &[own]), None),
            ("not read", "a", Err(timeout), build("b", new, &[own]), None),
            (
                "older",
                "a",
                Ok(Some(build("a", new, &[]))),
                build("b", old, &[own]),
                Some(""),
            ),
            (
                "one build, once without a digest",
                "a",
                Ok(Some(build("a", new, &[]))),
                build("a", new, &[own]),
                Some(""),
            ),
            (
                "one build under two names",
                "a",
                Ok(Some(build("a", new, &[other]))),
                build("a", new, &[own]),
                Some(""),
            ),
            (
                "the digest of another repository",
                "a",
                Ok(Some(build("a", old, &[other]))),
                build("b", new, &[other, own]),
                Some("sha256:own"),
            ),
            (
                "a digest that is the ID of the other build",
                "a",
                Ok(Some(build("a", "", &[]))),
                build("b", new, &["honeygain/honeygain@sha256:a"]),
                Some("sha256:a"),
            ),
        ];
        let h = setup_real_catalog_harness();
        h.fence.set_status(active_fence_status());
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        let deploy = h
            .mgr
            .deploy_service("honeygain", &vals, DeployOptions::default());
        deploy.await.unwrap();
        // What Docker was asked for, without what only reads.
        let changes = |from: usize| {
            let calls = h.runtime.calls().split_off(from);
            let reads = ["inspect:", "pull:", "list", "status"];
            let all = calls.into_iter();
            all.filter(|c| !reads.iter().any(|r| c.starts_with(r)))
                .collect::<Vec<_>>()
        };
        for mode in [MODE_NOTIFY, MODE_AUTO] {
            let none = BTreeMap::new();
            h.mgr.save_image_updates(mode, 0, &none).unwrap();
            for (case, runs, says, latest, digest) in cases.clone() {
                let case = format!("{case}, {mode}");
                let full = |id: &str| format!("sha256:{id}{}", "0".repeat(8));
                let with_id = |mut b: LocalImage| {
                    b.id = full(&b.id);
                    b
                };
                let latest = with_id(latest);
                h.no_drift("honeygain").await;
                h.runtime.set_running_build("honeygain", &full(runs));
                h.runtime.set_digests(TAG, None, Some(latest.id.clone()));
                h.runtime.set_build(&latest.id, Ok(Some(latest.clone())));
                if latest.id != full(runs) {
                    h.runtime
                        .set_build(&full(runs), says.map(|b| b.map(with_id)));
                }
                h.app
                    .with_store(|s| s.connection().execute("DELETE FROM image_updates", []))
                    .unwrap()
                    .unwrap();
                let from = h.runtime.calls().len();
                let round = h.mgr.run_image_updates(true).await.unwrap();
                let rows = h.mgr.get_image_updates().unwrap().history;
                let want = match (digest, mode) {
                    (None, _) => RESULT_UNKNOWN,
                    (Some(""), _) => RESULT_CURRENT,
                    (Some(_), MODE_NOTIFY) => RESULT_AVAILABLE,
                    (Some(_), _) => RESULT_UPDATED,
                };
                assert_eq!(round["honeygain"], want, "{case}");
                if want != RESULT_UPDATED {
                    assert!(changes(from).is_empty(), "{case}: {:?}", changes(from));
                }
                let Some(digest) = digest.filter(|d| !d.is_empty()) else {
                    assert!(rows.is_empty(), "{case}");
                    continue;
                };
                assert_eq!(rows[0].old_image, full(runs), "{case}");
                assert_eq!(rows[0].new_image, latest.id, "{case}");
                assert_eq!(rows[0].old_digest, "", "{case}");
                assert_eq!(rows[0].new_digest, digest, "{case}");
                if mode == MODE_AUTO {
                    assert!(!changes(from).is_empty(), "{case}");
                    // The build is there now, so the next round does nothing.
                    h.no_drift("honeygain").await;
                    let from = h.runtime.calls().len();
                    let round = h.mgr.run_image_updates(true).await.unwrap();
                    assert_eq!(round["honeygain"], RESULT_CURRENT, "{case}");
                    assert!(changes(from).is_empty(), "{case}: {:?}", changes(from));
                }
            }
        }
    }

    /// Go `imageUpdateBlocker` drift (`app_image_updates.go:346-348`): a container that
    /// differs from what a redeploy builds is left alone; with no drift the update runs.
    #[tokio::test]
    async fn a_drifted_container_is_not_replaced_by_an_automatic_update() {
        let h = setup_real_catalog_harness();
        h.fence.set_status(active_fence_status());
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        h.mgr
            .deploy_service("honeygain", &vals, DeployOptions::default())
            .await
            .unwrap();
        h.mgr
            .save_image_updates(MODE_AUTO, 0, &BTreeMap::new())
            .unwrap();
        h.runtime.set_digests(
            "honeygain/honeygain:0.9.0",
            None,
            Some("sha256:newbuild".to_owned()),
        );

        // The running container has a device a redeploy would not pass in, or nobody can say what
        // it was made with.
        let id = h.container("honeygain").await;
        let shape = |id: &str, devices: &[&str]| cashpilot_desktop_app::ContainerShape {
            id: id.to_owned(),
            slug: "honeygain".to_owned(),
            instance: 1,
            devices: devices.iter().map(|&d| d.to_owned()).collect(),
            ..Default::default()
        };
        for (shapes, why) in [
            (
                Some(vec![shape(&id, &["/dev/sda"])]),
                "differs from what a redeploy builds",
            ),
            (None, "could not be read"),
            (Some(vec![shape("another", &[])]), "could not be read"),
        ] {
            h.runtime.set_shapes(shapes);
            h.app
                .with_store(|s| s.connection().execute("DELETE FROM image_updates", []))
                .unwrap()
                .unwrap();
            let before = h.runtime.calls().len();
            let outcomes = h.mgr.run_image_updates(true).await.unwrap();
            assert_eq!(
                outcomes.get("honeygain").map(String::as_str),
                Some(RESULT_SKIPPED),
                "{why}"
            );
            let view = h.mgr.get_image_updates().unwrap();
            let row = view.history.iter().find(|r| r.slug == "honeygain").unwrap();
            assert!(row.detail.contains(why), "{}", row.detail);
            assert!(
                !h.runtime.calls()[before..]
                    .iter()
                    .any(|c| c.starts_with("deploy:")),
                "never replaced: {why}"
            );
        }

        // No drift, but secrets as a file is chosen, and the new container would have them in its
        // settings: the old one stays.
        h.no_drift("honeygain").await;
        let choose = |mode: Option<&str>| {
            let dir = image_updates::app_dir_of(&h.app).unwrap();
            let mode = mode.map(str::to_owned);
            image_updates::update_config_locked(&dir, |cfg| {
                cfg.earner_secrets = mode;
                Ok(())
            })
            .unwrap();
        };
        choose(Some("file"));
        let before = h.runtime.calls().len();
        let outcomes = h.mgr.run_image_updates(true).await.unwrap();
        assert_ne!(
            outcomes.get("honeygain").map(String::as_str),
            Some(RESULT_UPDATED)
        );
        let deployed = |c: &String| c.starts_with("deploy:");
        assert!(!h.runtime.calls()[before..].iter().any(deployed));
        // With the start program the update gives the new container its login as a file.
        h.runtime.set_start_programs(ct::StartPrograms {
            amd64: Some(b"for amd64"),
            arm64: Some(b"for arm64"),
        });
        // A newer build, because the one before is held.
        h.runtime.set_digests(
            "honeygain/honeygain:0.9.0",
            None,
            Some("sha256:next".to_owned()),
        );
        let outcomes = h.mgr.run_image_updates(true).await.unwrap();
        assert_eq!(
            outcomes.get("honeygain").map(String::as_str),
            Some(RESULT_UPDATED)
        );
        let new = h.runtime.specs().pop().unwrap();
        assert_eq!(new.keys_in_file, ["HONEYGAIN_PASSWORD"]);
    }

    /// The fake runtime, with `deploy` failing the way `DockerEngine` fails an image
    /// update whose new build did not pass its check (docker-engine api.rs `roll_back` ->
    /// `ContainerError::Failed("image update undone: ...")`).
    struct UndoingRuntime {
        inner: Arc<FakeContainerRuntime>,
        undo: std::sync::atomic::AtomicBool,
        deploys: std::sync::atomic::AtomicUsize,
        /// Every copy removal reports, after the copy went, that its volume stayed.
        leave_volumes: std::sync::atomic::AtomicBool,
        /// Every deploy of copy 2 or later fails, and so does, while volumes are left, every
        /// removal of copy 3 or later.
        fail_copies: std::sync::atomic::AtomicBool,
    }

    /// A bound session whose copy removals remove the copy, then fail the way
    /// `DockerEngine` fails a volume Docker kept (docker-engine `remove_copy_volumes`, Go
    /// `*VolumesLeftError`, copies.go:290-310).
    struct LeavingSession {
        inner: Box<dyn ct::BoundContainerSession>,
        fail_later_copies: bool,
    }

    impl ct::BoundContainerSession for LeavingSession {
        fn session_id(&self) -> &str {
            self.inner.session_id()
        }
        fn remove<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            plan: &'a RemovalPlan,
            instance: u32,
            opts: ct::RemoveOptions,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                let deletes = opts.delete_data;
                self.inner
                    .remove(held, plan, instance, opts, cancel)
                    .await?;
                match deletes {
                    true => Err(ContainerError::VolumesLeft(vec![
                        "main (in use)".to_owned(),
                    ])),
                    false => Ok(()),
                }
            })
        }
        fn plan_removal<'a>(
            &'a self,
            slug: &'a str,
            critical: Option<&'a BTreeMap<String, String>>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
            self.inner.plan_removal(slug, critical, cancel)
        }
        fn removal_report<'a>(
            &'a self,
            names: &'a [String],
            cancel: CancellationToken,
        ) -> BoxFuture<'a, RemovalResult> {
            self.inner.removal_report(names, cancel)
        }
        fn copies<'a>(
            &'a self,
            slug: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Vec<u32>, ContainerError>> {
            self.inner.copies(slug, cancel)
        }
        fn remove_copy<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            slug: &'a str,
            copy_index: u32,
            stop_timeout_secs: u32,
            volumes: &'a [String],
            confirmed: Option<&'a RemovalPlan>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                if self.fail_later_copies && copy_index > 2 {
                    return Err(ContainerError::Failed("copy removal failed".to_owned()));
                }
                self.inner
                    .remove_copy(
                        held,
                        slug,
                        copy_index,
                        stop_timeout_secs,
                        volumes,
                        confirmed,
                        cancel,
                    )
                    .await?;
                Err(ContainerError::VolumesLeft(vec![format!(
                    "could not delete volume {slug}-copy{copy_index}: volume is in use"
                )]))
            })
        }
        fn remove_all_proxied<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            slug: &'a str,
            confirmed: Option<&'a RemovalPlan>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Vec<String>, ContainerError>> {
            self.inner.remove_all_proxied(held, slug, confirmed, cancel)
        }
    }

    impl ContainerRuntime for UndoingRuntime {
        fn status(&self, cancel: CancellationToken) -> BoxFuture<'_, ct::RuntimeStatus> {
            self.inner.status(cancel)
        }
        fn list(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ct::ContainerInfo>, ContainerError>> {
            self.inner.list(cancel)
        }
        fn container_shapes(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ct::ContainerShape>, ContainerError>> {
            self.inner.container_shapes(cancel)
        }
        fn deploy<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            spec: &'a ct::DeploySpec,
            gate: ct::StartGate<'a>,
            progress: &'a (dyn Fn(&str) + Send + Sync),
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ct::ContainerInfo, ContainerError>> {
            use std::sync::atomic::Ordering;
            self.deploys.fetch_add(1, Ordering::SeqCst);
            if self.fail_copies.load(Ordering::SeqCst) && spec.instance >= 2 {
                return Box::pin(async {
                    Err(ContainerError::Failed("copy start failed".to_owned()))
                });
            }
            if self.undo.load(Ordering::SeqCst) {
                return Box::pin(async {
                    Err(ContainerError::Failed(format!(
                        "{IMAGE_UPDATE_UNDONE_PREFIX}The new build stopped (exited) during its check; the old container is running again"
                    )))
                });
            }
            self.inner.deploy(held, spec, gate, progress, cancel)
        }
        fn inspect<'a>(
            &'a self,
            slug: &'a str,
            instance: u32,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ct::ContainerDetails, ContainerError>> {
            self.inner.inspect(slug, instance, cancel)
        }
        fn stats(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ct::ContainerStats>, ContainerError>> {
            self.inner.stats(cancel)
        }
        fn pull<'a>(
            &'a self,
            image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String, ContainerError>> {
            self.inner.pull(image, cancel)
        }
        fn local_image<'a>(
            &'a self,
            image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Option<LocalImage>, ContainerError>> {
            self.inner.local_image(image, cancel)
        }
        fn local_digest<'a>(
            &'a self,
            image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
            self.inner.local_digest(image, cancel)
        }
        fn remote_digest<'a>(
            &'a self,
            image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
            self.inner.remote_digest(image, cancel)
        }
        fn events(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ct::ContainerEvent>, ContainerError>> {
            self.inner.events(cancel)
        }
        fn create_network<'a>(
            &'a self,
            name: &'a str,
            labels: &'a BTreeMap<String, String>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            self.inner.create_network(name, labels, cancel)
        }
        fn connect_network<'a>(
            &'a self,
            network: &'a str,
            container_id: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            self.inner.connect_network(network, container_id, cancel)
        }
        fn start<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            slug: &'a str,
            instance: u32,
            gate: ct::StartGate<'a>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            self.inner.start(held, slug, instance, gate, cancel)
        }
        fn stop<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            slug: &'a str,
            instance: u32,
            timeout_secs: u32,
            note: ct::StopNote<'a>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            self.inner
                .stop(held, slug, instance, timeout_secs, note, cancel)
        }
        fn restart<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            slug: &'a str,
            instance: u32,
            gate: ct::StartGate<'a>,
            timeout_secs: u32,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            self.inner
                .restart(held, slug, instance, gate, timeout_secs, cancel)
        }
        fn direct_slugs(
            &self,
            all: bool,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<ct::DirectServices, ContainerError>> {
            self.inner.direct_slugs(all, cancel)
        }
        fn settle_direct<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            slug: &'a str,
            hold: ct::DirectHold<'a>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ct::DirectSettled, ContainerError>> {
            self.inner.settle_direct(held, slug, hold, cancel)
        }
        fn remove<'a>(
            &'a self,
            held: &'a ct::HeldSlug,
            plan: &'a RemovalPlan,
            instance: u32,
            opts: ct::RemoveOptions,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            self.inner.remove(held, plan, instance, opts, cancel)
        }
        fn plan_removal<'a>(
            &'a self,
            slug: &'a str,
            critical: Option<&'a BTreeMap<String, String>>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
            self.inner.plan_removal(slug, critical, cancel)
        }
        fn logs<'a>(
            &'a self,
            slug: &'a str,
            instance: u32,
            lines: usize,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String, ContainerError>> {
            self.inner.logs(slug, instance, lines, cancel)
        }
        fn open_session(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Box<dyn ct::BoundContainerSession>, ContainerError>> {
            Box::pin(async move {
                let inner = self.inner.open_session(cancel).await?;
                if self.leave_volumes.load(std::sync::atomic::Ordering::SeqCst) {
                    Ok(Box::new(LeavingSession {
                        inner,
                        fail_later_copies: self
                            .fail_copies
                            .load(std::sync::atomic::Ordering::SeqCst),
                    }) as Box<dyn ct::BoundContainerSession>)
                } else {
                    Ok(inner)
                }
            })
        }
    }

    /// Go Deploy scale-down (services/manager.go:696-716, app.go:1911-1914): a copy that
    /// went while its volume stayed on disk does not stop the scale-down. Every extra copy
    /// goes, the record is written at the new count, and the answer names the volumes.
    #[tokio::test]
    async fn scale_down_goes_on_after_a_copy_volume_stays() {
        let wrapped = std::sync::Mutex::new(None::<Arc<UndoingRuntime>>);
        let h = setup_real_catalog_harness_with(Some(&|inner| {
            let rt = Arc::new(UndoingRuntime {
                inner,
                undo: std::sync::atomic::AtomicBool::new(false),
                deploys: std::sync::atomic::AtomicUsize::new(0),
                leave_volumes: std::sync::atomic::AtomicBool::new(false),
                fail_copies: std::sync::atomic::AtomicBool::new(false),
            });
            *wrapped.lock().unwrap() = Some(rt.clone());
            rt
        }));
        let rt = wrapped.lock().unwrap().clone().unwrap();
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        let deploy = |n: u32| DeployOptions {
            instances: Some(n),
            ..DeployOptions::default()
        };
        h.mgr
            .deploy_service("honeygain", &vals, deploy(3))
            .await
            .unwrap();
        rt.leave_volumes
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let err = h
            .mgr
            .deploy_service("honeygain", &vals, deploy(1))
            .await
            .unwrap_err();
        assert!(
            err.contains("could not delete volume honeygain-copy2"),
            "{err}"
        );
        assert!(
            err.contains("could not delete volume honeygain-copy3"),
            "{err}"
        );
        let record = lifecycle::get_deployment(&h.app, "honeygain")
            .unwrap()
            .unwrap();
        assert_eq!(record.instances, 1);
        let left = h.runtime.list(CancellationToken::new()).await.unwrap();
        assert_eq!(
            left.iter().filter(|c| c.slug == "honeygain").count(),
            1,
            "only the primary stays: {left:?}"
        );
    }

    fn copies_that_fail() -> (TestHarness, Arc<UndoingRuntime>) {
        let wrapped = std::sync::Mutex::new(None::<Arc<UndoingRuntime>>);
        let h = setup_real_catalog_harness_with(Some(&|inner| {
            let rt = Arc::new(UndoingRuntime {
                inner,
                undo: std::sync::atomic::AtomicBool::new(false),
                deploys: std::sync::atomic::AtomicUsize::new(0),
                leave_volumes: std::sync::atomic::AtomicBool::new(false),
                fail_copies: std::sync::atomic::AtomicBool::new(false),
            });
            *wrapped.lock().unwrap() = Some(rt.clone());
            rt
        }));
        let rt = wrapped.lock().unwrap().clone().unwrap();
        (h, rt)
    }

    fn honeygain(password: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), password.to_owned()),
        ])
    }

    fn copies(n: u32) -> DeployOptions {
        DeployOptions {
            instances: Some(n),
            ..DeployOptions::default()
        }
    }

    /// The errors that were shown since the last question.
    fn told(h: &TestHarness) -> Vec<(String, String)> {
        let events = h.shown.events();
        h.shown.clear();
        let error = |e| match e {
            AppEvent::Error { scope, error } => Some((scope, error)),
            _ => None,
        };
        events.into_iter().filter_map(error).collect()
    }

    fn password_of(h: &TestHarness) -> Option<String> {
        let saved = h.app.get_credentials("honeygain").unwrap();
        saved.get("HONEYGAIN_PASSWORD").cloned()
    }

    /// What Go refuses before it touches anything (manager.go:537-565), and what this build cannot
    /// do. Nothing is saved, and the user reads why once.
    #[tokio::test]
    async fn a_refused_deploy_touches_nothing() {
        let h = setup_real_catalog_harness();
        let own_image = || DeployOptions {
            image: Some("ghcr.io/example/other:1".to_owned()),
            ..DeployOptions::default()
        };
        let choose = |mode: Option<&str>| {
            let dir = image_updates::app_dir_of(&h.app).unwrap();
            let mode = mode.map(str::to_owned);
            image_updates::update_config_locked(&dir, |cfg| {
                cfg.earner_secrets = mode;
                Ok(())
            })
            .unwrap();
        };
        let service = |is: &dyn Fn(&ServiceRecord) -> bool| {
            let all = h.mgr.catalog.shared_catalog();
            let mut all = all.services().iter().map(catalog_ops::service_from_catalog);
            all.find(|s| is(s) && !deploy_rules::is_retired_status(&s.status))
        };
        let filled = |svc: &ServiceRecord| -> BTreeMap<String, String> {
            let required = svc.docker.env.iter().filter(|f| f.required);
            let value = |key: &str| match key.ends_with("EMAIL") {
                true => "a@example.com".to_owned(),
                false => "worker1".to_owned(),
            };
            required.map(|f| (f.key.clone(), value(&f.key))).collect()
        };
        let gpu = service(&|s| s.docker.gpu.is_some()).expect("one with a GPU");
        let gated = service(&|s| s.docker.fence_gated).expect("one with NET_ADMIN");
        let all = h.mgr.catalog.shared_catalog();
        let mut all = all.services().iter().map(catalog_ops::service_from_catalog);
        let retired = all.find(|s| deploy_rules::is_retired_status(&s.status));
        let retired = retired.expect("a retired one");
        let hg = honeygain(&sample("hg"));
        let cases = [
            ("honeygain", hg.clone(), copies(0), "between 1 and 10", None),
            (
                "honeygain",
                hg.clone(),
                copies(11),
                "between 1 and 10",
                None,
            ),
            (&gpu.slug, filled(&gpu), own_image(), "GPU", None),
            (&gated.slug, filled(&gated), own_image(), "NET_ADMIN", None),
            (
                &retired.slug,
                BTreeMap::new(),
                copies(1),
                "is retired",
                None,
            ),
            ("honeygain", hg, copies(1), "file", Some("file")),
        ];
        for (slug, values, opts, why, secrets) in cases {
            choose(secrets);
            let before = h.runtime.calls().len();
            told(&h);
            let e = h.mgr.deploy(slug, &values, opts).await.unwrap_err();
            assert_eq!(e.reached, Reached::Refused, "{slug}: {}", e.message);
            assert!(e.message.contains(why), "{slug}: {}", e.message);
            assert_eq!(e.logins, Logins::NotAsked, "{slug}");
            let deployed = |c: &String| c.starts_with("deploy:");
            assert!(!h.runtime.calls()[before..].iter().any(deployed), "{slug}");
            assert!(h.app.get_credentials(slug).unwrap().is_empty(), "{slug}");
            assert_eq!(told(&h), [("deploy".to_owned(), e.message)], "{slug}");
        }

        // Docker does not say what runs now, so nobody could say what a deploy has done.
        choose(None);
        let silent = ContainerError::Failed("no answer".to_owned());
        h.runtime.set_failure(Some(silent));
        let before = h.runtime.calls().len();
        let values = honeygain(&sample("hg"));
        let e = h.mgr.deploy("honeygain", &values, copies(1)).await;
        assert_eq!(e.unwrap_err().reached, Reached::Refused);
        let calls = h.runtime.calls().split_off(before);
        assert!(!calls.iter().any(|c| c.starts_with("deploy:")), "{calls:?}");
    }

    fn choose_file(h: &TestHarness) {
        let dir = image_updates::app_dir_of(&h.app).unwrap();
        image_updates::update_config_locked(&dir, |cfg| {
            cfg.earner_secrets = Some("file".to_owned());
            Ok(())
        })
        .unwrap();
        h.runtime.set_start_programs(ct::StartPrograms {
            amd64: Some(b"for amd64"),
            arm64: Some(b"for arm64"),
        });
    }

    /// The engine learns which variables go into the file, for every copy.
    #[tokio::test]
    async fn every_copy_gets_its_logins_as_a_file() {
        let h = setup_real_catalog_harness();
        let hg = honeygain(&sample("hg"));
        h.mgr.deploy("honeygain", &hg, copies(1)).await.unwrap();
        assert!(h.runtime.specs()[0].keys_in_file.is_empty(), "not chosen");
        choose_file(&h);
        h.mgr.deploy("honeygain", &hg, copies(3)).await.unwrap();
        let specs = h.runtime.specs().split_off(1);
        assert_eq!(specs.len(), 3);
        for spec in &specs {
            assert_eq!(
                spec.keys_in_file,
                ["HONEYGAIN_PASSWORD"],
                "{}",
                spec.instance
            );
        }
    }

    /// Two fields with the same text: Docker would show the login under the other name. The text
    /// says what to do, holds no value, and what runs is not touched.
    #[tokio::test]
    async fn one_text_in_two_fields_is_refused_with_the_way_out() {
        let h = setup_real_catalog_harness();
        choose_file(&h);
        let hg = honeygain(&sample("hg"));
        h.mgr.deploy("honeygain", &hg, copies(1)).await.unwrap();
        let before = h.runtime.calls().len();
        let twice = honeygain("a@example.com");
        let e = h.mgr.deploy("honeygain", &twice, copies(1)).await;
        let e = e.unwrap_err();
        assert_eq!(e.reached, Reached::Refused);
        for part in [
            "HONEYGAIN_PASSWORD",
            "HONEYGAIN_EMAIL",
            "different texts",
            "delivery\" to env",
        ] {
            assert!(e.message.contains(part), "{part}: {}", e.message);
        }
        assert!(!e.message.contains("a@example.com"), "{}", e.message);
        for call in &h.runtime.calls()[before..] {
            let changes = ["deploy:", "stop:", "remove:", "prepare"];
            assert!(!changes.iter().any(|c| call.starts_with(c)), "{call}");
        }
        assert_eq!(password_of(&h), Some(sample("hg")), "not saved");
    }

    /// No service of the catalog is refused by its own definition. Every field has its own text,
    /// also the optional ones, and the first two copies are looked at.
    #[test]
    fn every_catalog_service_with_logins_can_have_them_as_a_file() {
        let h = setup_real_catalog_harness();
        let programs = ct::StartPrograms {
            amd64: Some(b"for amd64"),
            arm64: Some(b"for arm64"),
        };
        let image = secretenv::ImageRun {
            entrypoint: vec!["/app/run".to_owned()],
            cmd: vec!["serve".to_owned()],
            user: String::new(),
        };
        let mut seen = Vec::new();
        let all = h.mgr.catalog.shared_catalog();
        for svc in all.services().iter().map(catalog_ops::service_from_catalog) {
            let covered = secretenv::SecretService::from_catalog(&svc.raw, svc.custom);
            let keys = secretenv::keys_in_file(&covered, &svc.slug);
            if keys.is_empty() || deploy_rules::is_retired_status(&svc.status) {
                continue;
            }
            for optional in [false, true] {
                let mut env = BTreeMap::new();
                for (n, field) in svc.docker.env.iter().enumerate() {
                    let secret = field.secret && !field.has_seed_file;
                    let text = match (secret, &field.default) {
                        (true, _) => sample(&format!("{}-{n}", svc.slug)),
                        (false, preset) if !preset.is_empty() => {
                            preset.replace("{hostname}", "box")
                        }
                        _ => format!("plain{n}"),
                    };
                    if field.required || secret || optional {
                        env.insert(field.key.clone(), text);
                    }
                }
                for copy in 1..=2 {
                    let mut env = env.clone();
                    if deploy_rules::apply_copy_env(&svc, &mut env, copy).is_err() {
                        continue;
                    }
                    let template = svc.docker.command.trim();
                    let cmd = deploy_rules::build_command_args(template, &env);
                    let entrypoint = &svc.docker.entrypoint;
                    for machine in ["amd64", "arm64"] {
                        let at = format!("{} copy {copy} on {machine}", svc.slug);
                        let plan = secretenv::plan_secrets(&secretenv::PlanInput {
                            slug: &svc.slug,
                            keys: &keys,
                            env: &env,
                            cmd: &cmd,
                            entrypoint: (!entrypoint.is_empty()).then_some(entrypoint),
                            image: &image,
                            shim: programs.of(machine),
                        });
                        let plan = plan.unwrap_or_else(|e| panic!("{at}: {e:?}"));
                        let plan = plan.unwrap_or_else(|| panic!("{at}: nothing in the file"));
                        assert_eq!(plan.keys, keys, "{at}");
                        let kept = format!("{:?} {:?}", plan.env, plan.cmd);
                        for key in &keys {
                            assert!(!kept.contains(&env[key]), "{at}: {key}");
                        }
                    }
                }
            }
            seen.push(svc.slug);
        }
        println!("{} services: {}", seen.len(), seen.join(" "));
        assert!(seen.len() > 10, "{seen:?}");
    }

    /// Docker refuses the first copy. What ran before still runs, so its logins stay.
    #[tokio::test]
    async fn a_deploy_that_starts_nothing_says_so_and_saves_nothing() {
        let h = setup_real_catalog_harness();
        let old = honeygain(&sample("old"));
        for before in [false, true] {
            if before {
                h.mgr.deploy("honeygain", &old, copies(1)).await.unwrap();
            }
            h.runtime.set_fail_step("deploy");
            told(&h);
            let new = honeygain(&sample("new"));
            let e = h
                .mgr
                .deploy("honeygain", &new, copies(1))
                .await
                .unwrap_err();
            h.runtime.set_fail_step("");
            assert_eq!(e.reached, Reached::NothingNew, "{}", e.message);
            assert_eq!(e.logins, Logins::NotAsked);
            assert_eq!(password_of(&h), before.then(|| sample("old")));
            assert_eq!(told(&h), [("deploy".to_owned(), e.message)]);
        }
    }

    /// Nobody knows whether the new copy runs: the user reads that, and that the logins are not
    /// saved.
    #[tokio::test]
    async fn a_deploy_with_an_unknown_end_says_that_too() {
        let h = setup_real_catalog_harness();
        h.runtime.leave_deploy_open();
        h.runtime.set_fail_step("deploy");
        told(&h);
        let new = honeygain(&sample("new"));
        let e = h
            .mgr
            .deploy("honeygain", &new, copies(1))
            .await
            .unwrap_err();
        assert_eq!(
            (e.reached, &e.logins),
            (Reached::Unknown, &Logins::NotAsked)
        );
        for key in [
            "go.runtime.recover.newMayRun",
            "go.app.lead.credentialsNotSaved",
        ] {
            let text = say(key, &[]);
            assert!(
                e.message.contains(text.trim_end_matches('.')),
                "{}",
                e.message
            );
        }
        assert_eq!(password_of(&h), None);
        assert_eq!(told(&h), [("deploy".to_owned(), e.message)]);

        // Another container than before has the name, so this one is not known either.
        let h = setup_real_catalog_harness();
        let reached = h.mgr.new_copy_started("honeygain", Some("gone")).await;
        assert_eq!(reached, Reached::Unknown);
        assert_eq!(
            h.mgr.new_copy_started("honeygain", None).await,
            Reached::NothingNew
        );
    }

    /// The first copy runs with the new logins, so they are kept for the next try, although the
    /// second one failed.
    #[tokio::test]
    async fn a_deploy_that_fails_after_its_first_copy_keeps_the_logins() {
        let (h, rt) = copies_that_fail();
        rt.fail_copies
            .store(true, std::sync::atomic::Ordering::SeqCst);
        h.runtime.set_wallet(WalletReport {
            created: true,
            ..WalletReport::default()
        });
        told(&h);
        let new = honeygain(&sample("new"));
        let e = h
            .mgr
            .deploy("honeygain", &new, copies(2))
            .await
            .unwrap_err();
        assert_eq!((e.reached, &e.logins), (Reached::Started, &Logins::Saved));
        assert!(e.wallet.is_some_and(|w| w.created));
        assert_eq!(password_of(&h), Some(sample("new")));
        assert_eq!(told(&h), [("deploy".to_owned(), e.message)]);
        let record = lifecycle::get_deployment(&h.app, "honeygain").unwrap();
        assert_eq!(record.map(|kept| kept.instances), Some(2));
    }

    /// It runs and it is recorded, and one thing after that did not work.
    #[tokio::test]
    async fn a_deploy_says_what_is_left_after_its_record() {
        let (h, rt) = copies_that_fail();
        let old = honeygain(&sample("old"));
        let done = h.mgr.deploy("honeygain", &old, copies(2)).await.unwrap();
        assert_eq!(done.logins, Logins::Saved);
        assert!(!done.record.container_id.is_empty() && done.volumes_left.is_empty());
        assert_eq!(told(&h), []);

        rt.leave_volumes
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // The text of Docker happens to have what the user typed.
        let typed = "volume is in use";
        let values = honeygain(typed);
        let done = h.mgr.deploy("honeygain", &values, copies(1)).await;
        let done = done.unwrap();
        assert_eq!(done.volumes_left.len(), 1);
        assert!(!done.volumes_left[0].contains(typed), "{done:?}");
        assert_eq!(done.record.instances, 1);
        assert_eq!(
            told(&h),
            [("deploy".to_owned(), done.volumes_left[0].clone())]
        );

        let refuse = "CREATE TEMP TRIGGER no_save BEFORE INSERT ON credentials
                      BEGIN SELECT RAISE(ABORT, 'save refused'); END;
                      CREATE TEMP TRIGGER no_change BEFORE UPDATE ON credentials
                      BEGIN SELECT RAISE(ABORT, 'save refused'); END;";
        let done = h
            .app
            .with_store(|store| store.connection().execute_batch(refuse));
        done.unwrap().unwrap();
        let new = honeygain(&sample("new"));
        let done = h.mgr.deploy("honeygain", &new, copies(1)).await.unwrap();
        let Logins::NotSaved(why) = done.logins else {
            panic!("{:?}", done.logins);
        };
        assert!(why.contains("save refused"), "{why}");
        assert_eq!(password_of(&h).as_deref(), Some(typed));
        assert_eq!(told(&h), [("credentials".to_owned(), why)]);
    }

    /// The user asked for the deploy, and saved other logins while it waited for the service.
    #[tokio::test]
    async fn logins_saved_while_a_deploy_waits_stay() {
        let h = setup_real_catalog_harness();
        let seen = |h: &TestHarness| {
            let saves = h.app.lock_explicit_credential_saves().unwrap();
            saves.get("honeygain").copied().unwrap_or(0)
        };
        let asked = seen(&h);
        {
            let mut saves = h.app.lock_explicit_credential_saves().unwrap();
            let newer = honeygain(&sample("newer"));
            h.app.save_credentials("honeygain", &newer).unwrap();
            *saves.entry("honeygain".to_owned()).or_insert(0) += 1;
        }
        let deploy = |saves_seen| {
            let opts = DeployOptions {
                saves_seen,
                ..DeployOptions::default()
            };
            let form = honeygain(&sample("form"));
            let mgr = h.mgr.clone();
            async move { mgr.deploy("honeygain", &form, opts).await.unwrap().logins }
        };
        assert_eq!(deploy(Some(asked)).await, Logins::NewerKept);
        assert_eq!(password_of(&h), Some(sample("newer")));
        // Without the number it counts from here, as before.
        assert_eq!(deploy(None).await, Logins::Saved);
        assert_eq!(password_of(&h), Some(sample("form")));
        assert_eq!(deploy(Some(seen(&h))).await, Logins::Saved);
    }

    /// Docker repeats what it got, as it is or encoded. Neither the answer nor an event has it,
    /// also for a service of the user, whose secrets the caller does not know.
    #[tokio::test]
    async fn no_text_of_a_deploy_has_a_secret() {
        let secret = ["p w\"", "ä/x", "+9"].concat();
        let h = setup_real_catalog_harness();
        let custom = CustomDefinition {
            name: "Worker".to_owned(),
            image: "ghcr.io/example/worker:1.0".to_owned(),
            env: vec![CustomEnv {
                key: "API_TOKEN".to_owned(),
                value: secret.clone(),
                secret: true,
            }],
            command: String::new(),
            data_path: String::new(),
            mem_limit: "512m".to_owned(),
        };
        let custom = h.mgr.save_custom_service("", &custom).unwrap().slug;
        let percent: String = secret
            .bytes()
            .map(|b| match b {
                b if b.is_ascii_alphanumeric() => char::from(b).to_string(),
                b => format!("%{b:02X}"),
            })
            .collect();
        let quoted = serde_json::json!(secret).to_string();
        for said in [secret.clone(), percent, quoted] {
            h.runtime
                .refuse_deploys(&format!("invalid variable KEY={said} in /mnt/data"));
            for (slug, values) in [
                ("honeygain", honeygain(&secret)),
                (custom.as_str(), BTreeMap::new()),
            ] {
                told(&h);
                let e = h.mgr.deploy(slug, &values, copies(1)).await.unwrap_err();
                assert!(!e.message.contains(&said), "{slug}: {}", e.message);
                assert!(!e.message.contains(&secret), "{slug}: {}", e.message);
                // What is no secret stays, because the user needs it.
                let kept = e.message.contains("REDACTED") && e.message.contains(" in /mnt/data");
                assert!(kept, "{}", e.message);
                assert_eq!(told(&h), [("deploy".to_owned(), e.message)], "{slug}");
            }
        }
    }

    /// Another Docker client replaces a container of the service, or adds one, after the user
    /// confirmed. It stays, and the answer says to look again. One that is there before the first
    /// step costs nothing. A deploy that wants fewer copies asked nobody and takes it.
    #[tokio::test]
    async fn a_removal_by_the_user_takes_only_what_the_user_confirmed() {
        let changed = say("go.services.removalChanged", &[]);
        for (step, instance, first) in [
            ("copies", 3, true),
            ("remove_all_proxied", 0, true),
            ("remove_copy", 2, false),
            ("remove", 1, false),
        ] {
            let h = hold_harness().await;
            let before = h.runtime.calls().len();
            h.runtime.meddle_before(step, "honeygain", instance);
            let done = h.mgr.remove_service("honeygain", true, true).await;
            let e = done.unwrap_err();
            if step == "remove" {
                assert!(e.contains("of-another-client"), "{e}");
            } else {
                assert_eq!(e, changed, "{step}");
            }
            let calls = h.runtime.calls().split_off(before);
            if first {
                let touched =
                    |c: &String| c.contains(":not_wanted:") || c.contains(":remove_copy:");
                assert!(!calls.iter().any(touched), "{step}: {calls:?}");
            }
            if instance > 0 {
                let cancel = CancellationToken::new();
                let there = h.runtime.inspect("honeygain", instance, cancel).await;
                assert_eq!(there.unwrap().container_id, "of-another-client", "{step}");
            }
            // The user looks again, and now it is part of what is confirmed.
            h.mgr.remove_service("honeygain", true, true).await.unwrap();
            let rows = lifecycle::list_deployments(&h.app).unwrap();
            assert!(rows.iter().all(|r| r.slug != "honeygain"), "{step}");
        }
        let h = hold_harness().await;
        h.runtime.meddle_before("remove_copy", "honeygain", 2);
        let login = honeygain(&sample("hg"));
        let fewer = h.mgr.deploy("honeygain", &login, copies(1)).await;
        assert_eq!(fewer.unwrap().volumes_left, Vec::<String>::new());
        let cancel = CancellationToken::new();
        let there = h.runtime.inspect("honeygain", 2, cancel).await;
        assert!(matches!(there, Err(ContainerError::NotFound(_))));
    }

    fn base64(text: &str, last_two: &str, pad: &str) -> String {
        let digits: Vec<char> = ('A'..='Z')
            .chain('a'..='z')
            .chain('0'..='9')
            .chain(last_two.chars())
            .collect();
        let groups = text.as_bytes().chunks(3).map(|three| {
            let all = three.iter().fold(0, |all, b| all << 8 | usize::from(*b))
                << (8 * (3 - three.len()));
            let digit = |n: usize| digits[all >> (18 - 6 * n) & 63];
            let said: String = (0..=three.len()).map(digit).collect();
            said + &pad.repeat(3 - three.len())
        });
        groups.collect()
    }

    /// A container writes its login into its log, as it is or encoded. The window gets neither
    /// that nor an error with it. When the saved logins cannot be read, nobody can find them in the
    /// text, so there is no text. A service without a saved login shows its log all the same.
    #[tokio::test]
    async fn a_log_has_no_saved_login() {
        let secret = ["p w\"", "ä/x", "+9?>"].concat();
        let percent: String = secret
            .bytes()
            .map(|b| match b {
                b if b.is_ascii_alphanumeric() => char::from(b).to_string(),
                b => format!("%{b:02X}"),
            })
            .collect();
        let quoted = serde_json::json!(secret).to_string();
        let spellings = [
            secret.clone(),
            secret.to_uppercase(),
            percent.to_ascii_lowercase(),
            percent,
            base64(&secret, "+/", "="),
            base64(&secret, "-_", ""),
            quoted.trim_matches('"').to_owned(),
        ];
        let h = hold_harness().await;
        h.app
            .save_credentials("honeygain", &honeygain(&secret))
            .unwrap();
        let read = async |n| match n {
            1 => h.mgr.get_logs("honeygain", 1).await,
            n => h.mgr.get_copy_logs("honeygain", n, 1).await,
        };
        for n in [1, 2] {
            for said in &spellings {
                let line = |s: &str| format!("login with {s} at /mnt/data");
                h.runtime.push_log("honeygain", n, line(said));
                assert_eq!(read(n).await.unwrap(), line("REDACTED"), "{n}, {said}");
                let refused = ContainerError::Failed(line(said));
                h.runtime.set_failure(Some(refused));
                assert_eq!(read(n).await.unwrap_err(), line("REDACTED"), "{n}, {said}");
                h.runtime.set_failure(None);
            }
            h.runtime.push_log("honeygain", n, &secret);
        }
        h.app
            .with_store_mut(|store| {
                let spoil = "UPDATE credentials SET value = 'spoiled'";
                store.connection().execute(spoil, []).unwrap();
            })
            .unwrap();
        for n in [1, 2] {
            let e = read(n).await.unwrap_err();
            assert!(
                e.contains("saved credentials") && !e.contains(&secret),
                "{e}"
            );
        }
        h.runtime.push_log("mysterium", 1, "it runs");
        assert_eq!(h.mgr.get_logs("mysterium", 1).await.unwrap(), "it runs");
    }

    /// A login that the user saves while Docker reads the log does not let the one before through,
    /// in the log or in an error.
    #[tokio::test]
    async fn a_login_saved_during_the_read_hides_the_one_before_too() {
        let h = hold_harness().await;
        let logins = ["first", "second"].map(sample);
        let line = |[one, two]: [&str; 2]| format!("login with {one}, then {two}");
        let text = line([&logins[0], &logins[1]]);
        let clean = line(["REDACTED"; 2]);
        h.runtime.push_log("honeygain", 1, &text);
        let (app, second) = (Arc::clone(&h.app), honeygain(&logins[1]));
        h.runtime
            .set_during_logs(move || app.save_credentials("honeygain", &second).unwrap());
        for fails in [false, true] {
            h.app
                .save_credentials("honeygain", &honeygain(&logins[0]))
                .unwrap();
            let failure = fails.then(|| ContainerError::Failed(text.clone()));
            h.runtime.set_failure(failure);
            let read = h.mgr.get_logs("honeygain", 1).await;
            assert_eq!(read.is_err(), fails);
            assert_eq!(read.unwrap_or_else(|e| e), clean, "fails: {fails}");
        }
    }

    /// The user names the logins of a service freely, so no name of one may hide another. Each value
    /// goes as a whole, also one that has another one in it.
    #[tokio::test]
    async fn no_name_of_a_login_keeps_another_one_in_a_log() {
        let h = hold_harness().await;
        let short = sample("short");
        let long = format!("{short}-and-more");
        let login = |key: &str, value: &str| BTreeMap::from([(key.to_owned(), value.to_owned())]);
        let line = |[one, two]: [&str; 2]| format!("login with {one}, then {two}.");
        for (first, second) in [(&short, &long), (&long, &short)] {
            h.runtime
                .push_log("honeygain", 1, line([first.as_str(), second.as_str()]));
            let before = login("X", first);
            h.app.save_credentials("honeygain", &before).unwrap();
            let (app, after) = (Arc::clone(&h.app), login("before X", second));
            h.runtime
                .set_during_logs(move || app.save_credentials("honeygain", &after).unwrap());
            let read = h.mgr.get_logs("honeygain", 1).await.unwrap();
            assert_eq!(read, line(["REDACTED"; 2]));
        }
    }

    /// The same for a secret in the definition of a service and one that the user typed.
    #[tokio::test]
    async fn no_name_of_a_login_keeps_another_one_in_a_text() {
        let h = setup_real_catalog_harness();
        let (own, typed) = (sample("own"), sample("typed"));
        let custom = CustomDefinition {
            name: "Mine".to_owned(),
            image: "ghcr.io/example/mine:1".to_owned(),
            env: vec![CustomEnv {
                key: "X".to_owned(),
                value: own.clone(),
                secret: true,
            }],
            ..CustomDefinition::default()
        };
        let slug = h.mgr.save_custom_service("", &custom).unwrap().slug;
        let saved = BTreeMap::from([("own X".to_owned(), typed.clone())]);
        h.app.save_credentials(&slug, &saved).unwrap();
        let text = h.mgr.without_secrets(&slug, &format!("{own}, {typed}"));
        assert_eq!(text, "REDACTED, REDACTED");
    }

    /// A warning of the engine can be about any container.
    #[tokio::test]
    async fn a_warning_has_no_login_of_any_service() {
        let h = setup_real_catalog_harness();
        let (one, two) = (sample("one"), sample("two"));
        h.app
            .save_credentials("honeygain", &honeygain(&one))
            .unwrap();
        let other = BTreeMap::from([("MYST_KEY".to_owned(), two.clone())]);
        h.app.save_credentials("mysterium", &other).unwrap();
        h.runtime.warn(&format!("could not start: {one}, {two}"));
        told(&h);
        h.mgr.show_warnings();
        let want = "could not start: REDACTED, REDACTED".to_owned();
        assert_eq!(told(&h), [("containers".to_owned(), want)]);
    }

    /// What was typed is saved nowhere yet. While a deploy uses it, no event, bell text or history
    /// row of any task has it, and each warning of the engine is shown before that ends.
    #[tokio::test]
    async fn nobody_repeats_what_was_typed_and_is_not_saved() {
        let (password, words) = (sample("typed"), sample("wallet words"));
        for (step, scope) in [("deploy", "containers"), ("pull", "containers")] {
            let h = setup_real_catalog_harness();
            let mut opts = copies(1);
            opts.wallet_phrase = words.clone();
            if step == "pull" {
                set_route(&h.app, 7);
                opts.leave_route = Some(7);
                h.runtime.set_fail_step("pull");
            } else {
                h.runtime.refuse_deploys("no");
            }
            let text = format!("it had {password} and {words}");
            let clean = "it had REDACTED and REDACTED";
            h.runtime.warn(&text);
            let (app, other) = (Arc::clone(&h.app), text.clone());
            h.runtime.set_before_gate(move |_| {
                app.emit_error("activity", &other);
                app.emit_notice("activity", &other);
                app.tell(&other);
                lifecycle::record_runtime_event(&app, "other", "crashed", &other);
                Box::pin(async {})
            });
            told(&h);
            let done = h.mgr.deploy("honeygain", &honeygain(&password), opts).await;
            assert!(done.is_err(), "{step}");
            let shown = format!("{:?}", h.shown.events());
            let said = told(&h);
            assert!(
                said.contains(&(scope.to_owned(), clean.to_owned())),
                "{said:?}"
            );
            assert!(
                !shown.contains(&password) && !shown.contains(&words),
                "{shown}"
            );
            if step == "deploy" {
                assert_eq!(shown.matches(clean).count(), 4, "{shown}");
                let row = "SELECT detail FROM runtime_events WHERE event = 'crashed'";
                let read = |s: &mut cashpilot_store_desktop::Store| -> String {
                    s.connection().query_row(row, [], |r| r.get(0)).unwrap()
                };
                assert_eq!(h.app.with_store_mut(read).unwrap(), clean);
                let bell = format!("{:?}", h.app.notifications().await.unwrap());
                assert!(bell.contains(clean) && !bell.contains(&password), "{bell}");
            }
            assert!(h.runtime.take_warnings().is_empty(), "{step}");
            // It ends with the deploy.
            assert_eq!(h.app.without_hidden(&text), text);
        }
    }

    /// The history of a removal that failed has no login either.
    #[tokio::test]
    async fn the_history_has_no_login() {
        let (h, asked) = two_copies_to_remove().await;
        let password = sample("hg");
        let gone = ContainerError::Failed(format!("not with {password}"));
        h.runtime.set_failure(Some(gone));
        let done = h.mgr.remove_service_report("honeygain", &asked).await;
        done.unwrap_err();
        let row = "SELECT detail FROM runtime_events WHERE event = 'remove_error'";
        let read = |s: &mut cashpilot_store_desktop::Store| -> String {
            s.connection().query_row(row, [], |r| r.get(0)).unwrap()
        };
        let said = h.app.with_store_mut(read).unwrap();
        assert!(said.contains("not with REDACTED"), "{said}");
    }

    /// The deploy says what became of the wallet, and only the owner's own question gives the
    /// words.
    #[tokio::test]
    async fn a_deploy_tells_about_the_wallet_without_its_words() {
        let h = setup_real_catalog_harness();
        let report = WalletReport {
            created: true,
            generated: true,
            migrated: false,
            address: "public-address".to_owned(),
        };
        let words = sample("words");
        h.runtime.set_wallet(report.clone());
        h.runtime.set_wallet_words(words.clone());
        let opts = DeployOptions {
            wallet_mode: "generate".to_owned(),
            ..DeployOptions::default()
        };
        let done = h.mgr.deploy("sia-hostd", &sia_values(), opts).await;
        let done = done.unwrap();
        assert_eq!(done.wallet, Some(report));
        assert_eq!(done.record.wallet_address, "public-address");
        let row = lifecycle::get_deployment(&h.app, "sia-hostd").unwrap();
        assert_eq!(row.unwrap().wallet_address, "public-address");
        let history: String = h
            .app
            .with_store(|store| {
                store
                    .connection()
                    .query_row(
                        "SELECT group_concat(event || ' ' || detail) FROM runtime_events",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap()
            })
            .unwrap();
        assert!(history.contains("wallet_created"), "{history}");
        assert!(!format!("{done:?}{history}").contains(&words));

        let read = h.mgr.read_wallet_words("sia-hostd").await.unwrap();
        assert!(!format!("{read:?}").contains(&words), "{read:?}");
        assert_eq!(read.reveal(), words);
        let none = h.mgr.read_wallet_words("honeygain").await.unwrap_err();
        assert!(none.contains("keeps no wallet seed"), "{none}");

        // The real entry says how a wallet is made.
        let details = h.runtime.inspect("sia-hostd", 1, CancellationToken::new());
        let labels = details.await.unwrap().labels;
        let hint: cashpilot_docker_engine::SeedFileHint =
            serde_json::from_str(&labels[LABEL_SEED_FILE_HINT]).unwrap();
        assert_eq!((hint.chain.as_str(), hint.generate.len()), ("sia", 1));
        assert!(hint.phrase_pattern.contains("Recovery") && hint.address_pattern.contains("76"));
    }

    /// Go `ValidateImage` (manager.go:233-252).
    #[test]
    fn an_image_has_the_shape_that_go_takes() {
        let digest = format!("repo@sha256:{}", "a1".repeat(32));
        for good in [
            "repo",
            "owner/repo:1.2",
            "ghcr.io/owner/repo:V1_x",
            "localhost:5000/a__b/c--d",
            &digest,
            " repo ",
        ] {
            assert_eq!(validate_image_ref(good), Ok(()), "{good}");
        }
        let long = "a".repeat(256);
        for bad in [
            "https://example.com/foo",
            "UPPERCASE/repo:tag",
            "repo@md5:bad",
            "repo@sha256:abc",
            "--privileged",
            "a b",
            "repo:",
            "/repo",
            "repo/",
            "",
            &long,
        ] {
            assert!(validate_image_ref(bad).is_err(), "{bad}");
        }
    }

    /// D11, Go `withVolumesLeft` (app.go:1899): a deploy that cannot remove a copy after the
    /// volume of an earlier one stayed on disk answers with both, so the volume is not lost
    /// behind the later error.
    #[tokio::test]
    async fn a_copy_that_cannot_go_still_names_the_volumes_left() {
        let (h, rt) = copies_that_fail();
        let vals = honeygain(&sample("hg"));
        h.mgr
            .deploy_service("honeygain", &vals, copies(3))
            .await
            .unwrap();
        for flag in [&rt.leave_volumes, &rt.fail_copies] {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        let err = h
            .mgr
            .deploy_service("honeygain", &vals, copies(1))
            .await
            .unwrap_err();
        assert!(err.contains("copy removal failed"), "{err}");
        assert!(
            err.contains("could not delete volume honeygain-copy2"),
            "{err}"
        );
    }

    /// Go manager.go:630-660: the record comes before the scale-down, so without it no copy
    /// and no volume goes.
    #[tokio::test]
    async fn a_failed_record_write_leaves_the_other_copies_alone() {
        let (h, _) = copies_that_fail();
        let vals = honeygain(&sample("hg"));
        h.mgr
            .deploy_service("honeygain", &vals, copies(2))
            .await
            .unwrap();
        let refuse = "CREATE TEMP TRIGGER no_record BEFORE INSERT ON deployments
                      BEGIN SELECT RAISE(ABORT, 'record refused'); END;";
        h.app
            .with_store(|store| store.connection().execute_batch(refuse).unwrap())
            .unwrap();

        let err = h
            .mgr
            .deploy_service("honeygain", &vals, copies(1))
            .await
            .unwrap_err();
        assert!(err.contains("record refused"), "{err}");
        let left = h.runtime.list(CancellationToken::new()).await.unwrap();
        assert_eq!(left.iter().filter(|c| c.slug == "honeygain").count(), 2);
    }

    /// Proxy-only saved while a deploy, a start or a restart is under way stops the starts
    /// that have not happened: the first copy, a later one, and an action by name.
    #[tokio::test]
    async fn proxied_only_saved_meanwhile_stops_the_next_start() {
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        for during in [
            "deploy:honeygain:1",
            "deploy:honeygain:2",
            "start:honeygain:1",
            "start:honeygain:2",
            "restart:honeygain:1",
        ] {
            let h = setup_real_catalog_harness();
            let two = DeployOptions {
                instances: Some(2),
                ..DeployOptions::default()
            };
            if !during.starts_with("deploy") {
                h.mgr
                    .deploy_service("honeygain", &vals, two.clone())
                    .await
                    .unwrap();
            }
            let app = Arc::clone(&h.app);
            h.runtime.set_before_gate(move |call| {
                let app = Arc::clone(&app);
                Box::pin(async move {
                    if call == during {
                        let on = BTreeMap::from([("proxiedOnly".to_owned(), "true".to_owned())]);
                        app.save_settings(&on).await.unwrap();
                    }
                })
            });
            let done = match during {
                "start:honeygain:1" => h.mgr.start_service("honeygain").await,
                "start:honeygain:2" => h.mgr.start_service_copy("honeygain", 2).await,
                "restart:honeygain:1" => h.mgr.restart_service("honeygain").await,
                _ => h
                    .mgr
                    .deploy_service("honeygain", &vals, two)
                    .await
                    .map(drop),
            };
            let err = done.unwrap_err();
            assert!(err.contains("only through a proxy"), "{during}: {err}");
            let calls = h.runtime.calls();
            assert!(!calls.contains(&during.to_owned()), "{during}: {calls:?}");
        }
    }

    async fn proxied_only(h: &TestHarness, on: bool) {
        let set = BTreeMap::from([("proxiedOnly".to_owned(), on.to_string())]);
        h.app.save_settings(&set).await.unwrap();
    }

    /// Two copies of `honeygain` and the fence-gated `mysterium`, all running.
    async fn hold_harness() -> TestHarness {
        let h = setup_real_catalog_harness();
        h.fence.set_status(active_fence_status());
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        let two = DeployOptions {
            instances: Some(2),
            ..DeployOptions::default()
        };
        h.mgr.deploy_service("honeygain", &vals, two).await.unwrap();
        h.mgr
            .deploy_service("mysterium", &BTreeMap::new(), DeployOptions::default())
            .await
            .unwrap();
        h
    }

    fn stops_recorded(h: &TestHarness, slug: &str) -> Vec<String> {
        h.app
            .with_store(|store| {
                let mut stmt = store
                    .connection()
                    .prepare(
                        "SELECT detail FROM runtime_events WHERE slug = ?1 AND event = 'stopped'",
                    )
                    .unwrap();
                stmt.query_map([slug], |row| row.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap()
            })
            .unwrap()
    }

    /// The message of the bell entry about containers that are not settled.
    async fn unsettled_bell(h: &TestHarness) -> Option<String> {
        let bell = h.app.notifications().await.unwrap();
        bell.into_iter()
            .find(|n| n.message.starts_with("Could not finish changing: "))
            .map(|n| n.message)
    }

    /// Proxy-only holds every direct container and tells what it stopped once. Off again, it
    /// gives back what it took and starts nothing. A gated one waits for the user.
    #[tokio::test]
    async fn a_hold_follows_the_setting() {
        let h = hold_harness().await;
        let before = h.runtime.calls().len();
        assert!(h.mgr.hold_direct().await.is_empty());
        assert_eq!(h.runtime.calls().len(), before, "nothing to hold");

        proxied_only(&h, true).await;
        for _ in 0..2 {
            assert!(h.mgr.hold_direct().await.is_empty());
            assert_eq!(h.runtime.held_policies().len(), 3);
            assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"]);
            let told = stops_recorded(&h, "honeygain");
            assert_eq!(told.len(), 2, "{told:?}");
            assert!(told[0].contains("only through a proxy"), "{told:?}");
            for slug in ["honeygain", "mysterium"] {
                let row = lifecycle::get_deployment(&h.app, slug).unwrap().unwrap();
                assert_eq!(row.status, "stopped", "{slug}");
            }
        }

        proxied_only(&h, false).await;
        let before = h.runtime.calls().len();
        assert!(h.mgr.hold_direct().await.is_empty());
        assert!(h.runtime.held_policies().is_empty());
        let calls = h.runtime.calls().split_off(before);
        let only = |c: &String| c == "direct_slugs" || c.starts_with("settle_direct:");
        assert!(calls.iter().all(only), "{calls:?}");
        assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"]);
        h.mgr.start_service("mysterium").await.unwrap();
        assert!(h.fence.stopped().is_empty());
    }

    /// With the setting off, a recorded route holds its own service and no other.
    #[tokio::test]
    async fn a_recorded_route_holds_only_its_service() {
        let h = hold_harness().await;
        h.app
            .with_store_mut(|store| {
                let add = "INSERT INTO routes (slug, proxy_id, created_at) VALUES ('honeygain', 7, '2026-12-16T00:00:00Z')";
                store.connection().execute(add, []).unwrap();
            })
            .unwrap();
        assert!(h.mgr.hold_direct().await.is_empty());
        let held = h.runtime.held_policies();
        assert_eq!(
            held,
            [("honeygain".to_owned(), 1), ("honeygain".to_owned(), 2)]
        );
        let calls = h.runtime.calls();
        assert!(!calls.contains(&"settle_direct:mysterium".to_owned()));
    }

    /// What a pass could not finish is named in the bell until a later pass finished it.
    #[tokio::test]
    async fn the_bell_names_what_a_hold_left() {
        let h = hold_harness().await;
        proxied_only(&h, true).await;
        for way in ["busy", "policy", "no listing"] {
            let busy = (way == "busy").then(|| h.mgr.locker.try_lock("honeygain").unwrap());
            match way {
                "policy" => h.runtime.set_unsettled(&["honeygain"]),
                "no listing" => h
                    .runtime
                    .set_failure(Some(ContainerError::Failed("answer too large".to_owned()))),
                _ => {}
            }
            let left = h.mgr.hold_direct().await;
            let name = if way == "no listing" {
                "Docker"
            } else {
                "honeygain"
            };
            assert!(
                !left.is_empty() && left.iter().all(|l| l.contains(name)),
                "{way}: {left:?}"
            );
            let bell = unsettled_bell(&h).await.unwrap();
            assert!(bell.contains(&left.join(", ")), "{way}: {bell}");

            drop(busy);
            h.runtime.set_unsettled(&[]);
            h.runtime.set_failure(None);
            assert!(h.mgr.hold_direct().await.is_empty(), "{way}");
            assert_eq!(unsettled_bell(&h).await, None, "{way}");
        }
    }

    /// What Docker did not describe in the first list of a pass is still named when its later
    /// lists are whole.
    #[tokio::test]
    async fn what_a_pass_could_not_see_stays_named() {
        let h = hold_harness().await;
        proxied_only(&h, true).await;
        let one = "id-9 (Docker did not say its service)";
        h.runtime.set_undescribed(&[one]);
        assert_eq!(h.mgr.hold_direct().await, [one]);
        assert_eq!(h.runtime.held_policies().len(), 3, "the rest is done");
        assert!(unsettled_bell(&h).await.unwrap().contains(one));
    }

    /// Adds direct containers of six more services to the harness, `s0` to `s5`, which run.
    async fn six_more(h: &TestHarness) {
        for n in 0..6 {
            let slug = format!("s{n}");
            let (held, _g) = h.mgr.locker.try_lock(&slug).unwrap();
            let mut spec = DeploySpec::default();
            spec.slug = slug;
            spec.image = "example/image:1".to_owned();
            let cancel = tokio_util::sync::CancellationToken::new();
            h.runtime
                .deploy(
                    &held,
                    &spec,
                    cashpilot_desktop_app::open_gate(),
                    &|_| {},
                    cancel,
                )
                .await
                .unwrap();
        }
    }

    /// No restart policy waits for a stop. At most four services stop at a time. One stop that
    /// hangs or fails does not end the others, and what is not stopped is named.
    #[tokio::test]
    async fn a_hold_changes_every_policy_before_the_first_stop() {
        let h = hold_harness().await;
        six_more(&h).await;
        proxied_only(&h, true).await;
        let runtime = Arc::clone(&h.runtime);
        // How many stops run now, and the most there were.
        let running = Arc::new(std::sync::Mutex::new((0, 0)));
        let (count, release) = (Arc::clone(&running), Arc::new(tokio::sync::Notify::new()));
        let done = Arc::clone(&release);
        h.runtime.set_before_gate(move |call| {
            let (runtime, running) = (Arc::clone(&runtime), Arc::clone(&running));
            let release = Arc::clone(&release);
            Box::pin(async move {
                if !call.starts_with("stop_direct:") {
                    return;
                }
                assert_eq!(runtime.held_policies().len(), 9, "{call}");
                {
                    let mut n = running.lock().unwrap();
                    n.0 += 1;
                    n.1 = n.1.max(n.0);
                }
                if call == "stop_direct:honeygain" {
                    release.notified().await;
                } else {
                    for _ in 0..20 {
                        tokio::task::yield_now().await;
                    }
                }
                running.lock().unwrap().0 -= 1;
            })
        });
        let others = async {
            let stops = |c: &&String| c.starts_with("stop_direct:");
            for _ in 0..10_000 {
                if h.runtime.calls().iter().filter(stops).count() == 7 {
                    break;
                }
                tokio::task::yield_now().await;
            }
            done.notify_one();
        };
        let (left, ()) = tokio::join!(h.mgr.hold_direct(), others);
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(count.lock().unwrap().1, 4);
        for slug in ["honeygain", "mysterium", "s0", "s5"] {
            assert!(!stops_recorded(&h, slug).is_empty(), "{slug}");
        }
    }

    /// Another change has the service. Who waits for it reads that, and the wait goes on.
    #[tokio::test(start_paused = true)]
    async fn a_user_who_waits_for_another_change_reads_that() {
        let h = hold_harness().await;
        let waits = || {
            h.shown.events().iter().any(|e| {
                matches!(e, AppEvent::Notice { scope, message }
                    if scope == "containers" && message.contains("honeygain"))
            })
        };
        let other = h.mgr.locker().try_lock("honeygain").unwrap();
        let ends = async {
            while !waits() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            drop(other);
        };
        let (stopped, ()) = tokio::join!(h.mgr.stop_service("honeygain"), ends);
        stopped.unwrap();
    }

    /// The app ends while the stops run: so does the pass, and every stop that it did not see
    /// through is named.
    #[tokio::test]
    async fn a_hold_that_the_app_exit_ends_names_what_it_did_not_stop() {
        let h = hold_harness().await;
        six_more(&h).await;
        proxied_only(&h, true).await;
        let app = Arc::clone(&h.app);
        h.runtime.set_before_gate(move |call| {
            let app = Arc::clone(&app);
            Box::pin(async move {
                if call == "stop_direct:s2" {
                    app.cancel();
                }
            })
        });
        let left = h.mgr.hold_direct().await;
        for n in 3..6 {
            let slug = format!("s{n}");
            let named = left.iter().any(|l| l.starts_with(&slug));
            assert_eq!(named, stops_recorded(&h, &slug).is_empty(), "{left:?}");
        }
        assert!(!left.is_empty(), "{left:?}");
    }

    /// A setting that cannot be read stops nothing and gives nothing back.
    #[tokio::test]
    async fn a_hold_without_a_readable_setting_changes_nothing() {
        let h = hold_harness().await;
        let config = image_updates::app_dir_of(&h.app)
            .unwrap()
            .join("config.json");
        std::fs::write(config, "{corrupt json").unwrap();
        let left = h.mgr.hold_direct().await;
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(h.runtime.held_policies().is_empty());
        assert!(stops_recorded(&h, "honeygain").is_empty());
    }

    /// On and off quickly: the second pass waits for the first one, bell included, and what
    /// it finds is the newest setting.
    #[tokio::test]
    async fn a_second_hold_waits_and_goes_by_the_newest_setting() {
        let h = hold_harness().await;
        proxied_only(&h, true).await;
        let (app, first) = (
            Arc::clone(&h.app),
            Arc::new(std::sync::atomic::AtomicBool::new(true)),
        );
        h.runtime.set_before_gate(move |call| {
            let (app, first) = (Arc::clone(&app), Arc::clone(&first));
            Box::pin(async move {
                if call == "settle_direct:mysterium"
                    && first.swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    for _ in 0..50 {
                        tokio::task::yield_now().await;
                    }
                    let off = BTreeMap::from([("proxiedOnly".to_owned(), "false".to_owned())]);
                    app.save_settings(&off).await.unwrap();
                }
            })
        });
        let before = h.runtime.calls().len();
        let (_, left) = tokio::join!(h.mgr.hold_direct(), h.mgr.hold_direct());
        assert!(left.is_empty(), "{left:?}");
        let mut calls = h.runtime.calls().split_off(before);
        calls.retain(|c| c.contains("direct"));
        let one = [
            "direct_slugs",
            "settle_direct:honeygain",
            "settle_direct:mysterium",
            "stop_direct:honeygain",
        ];
        // The second one finds the switch off and no policy left to give back.
        assert_eq!(calls, one);
        for slug in ["honeygain", "mysterium"] {
            assert!(
                stops_recorded(&h, slug).is_empty(),
                "allowed before its stop"
            );
        }
        assert!(h.runtime.held_policies().is_empty());
        assert_eq!(unsettled_bell(&h).await, None);
    }

    /// The fence's guard starts a gated container by itself, so a stop by the user is noted
    /// before it, and goes when it failed or when the user starts or deploys it again.
    #[tokio::test]
    async fn a_stop_by_the_user_is_noted_until_the_user_starts_it() {
        let h = hold_harness().await;
        let node = ["cashpilot-mysterium"];
        for again in ["start", "restart", "deploy"] {
            h.mgr.stop_service("mysterium").await.unwrap();
            assert_eq!(h.fence.stopped(), node);
            match again {
                "start" => h.mgr.start_service("mysterium").await.unwrap(),
                "restart" => h.mgr.restart_service("mysterium").await.unwrap(),
                _ => {
                    let (none, opts) = (BTreeMap::new(), DeployOptions::default());
                    h.mgr
                        .deploy_service("mysterium", &none, opts)
                        .await
                        .unwrap();
                }
            }
            assert!(h.fence.stopped().is_empty(), "{again}");
        }

        h.runtime.set_fail_stops(true);
        h.mgr.stop_service("mysterium").await.unwrap_err();
        assert!(h.fence.stopped().is_empty(), "it still runs");
        h.runtime.set_fail_stops(false);

        // Without the note the guard could start it again. It is stopped all the same, and the
        // user is told. Nothing starts the other one.
        let broken = FirewallError::Failed("disk full".to_owned());
        h.fence.set_failure(Some(broken));
        let err = h.mgr.stop_service("mysterium").await.unwrap_err();
        assert!(err.contains("could not be noted: "), "{err}");
        let stops = |calls: Vec<String>| calls.iter().filter(|c| *c == "stop:mysterium:1").count();
        assert_eq!(stops(h.runtime.calls()), 5);
        h.mgr.stop_service("honeygain").await.unwrap();
        h.mgr.stop_service_copy("honeygain", 2).await.unwrap();
        h.fence.set_failure(None);
        // They count all the same, until the user takes them back.
        for name in h.fence.stopped() {
            h.app
                .engines()
                .lan_fence
                .mark_stopped(&name, false)
                .unwrap();
        }

        // One made before containers had the label is known by its service.
        h.runtime.change_details("mysterium", 1, |c| {
            c.labels.remove(LABEL_FENCE_GATED);
        });
        h.mgr.stop_service("mysterium").await.unwrap();
        assert_eq!(h.fence.stopped(), node);

        // Every copy of a deploy is wanted again.
        let copy = container_name("honeygain", 2);
        h.app.engines().lan_fence.mark_stopped(&copy, true).unwrap();
        let (none, opts) = (BTreeMap::new(), DeployOptions::default());
        h.mgr
            .deploy_service("honeygain", &none, opts)
            .await
            .unwrap();
        assert_eq!(h.fence.stopped(), node);
    }

    /// A start or restart after a deploy that did not finish undoes that deploy first, and the
    /// answer says what became of the version before it.
    #[tokio::test]
    async fn a_start_after_an_unfinished_deploy_says_what_became_of_it() {
        let again = "Deploy it again to get the new one";
        for restart in [false, true] {
            let user = async |h: &TestHarness, slug: &str| {
                if restart {
                    h.mgr.restart_service(slug).await
                } else {
                    h.mgr.start_service(slug).await
                }
            };
            let begun = |h: &TestHarness, slug: &str| {
                let of = format!("start:{slug}:1");
                h.runtime
                    .calls()
                    .iter()
                    .filter(|c| c.ends_with(&of))
                    .count()
            };

            // The undo started it, and that was the start.
            let h = hold_harness().await;
            h.app
                .engines()
                .lan_fence
                .mark_stopped("cashpilot-honeygain", true)
                .unwrap();
            h.runtime.set_before_start(|| Ok(Some(Back::Started)));
            let before = begun(&h, "honeygain");
            user(&h, "honeygain").await.unwrap();
            assert_eq!(begun(&h, "honeygain"), before, "no second start");
            assert!(h.fence.stopped().is_empty(), "wanted again");
            let told = shown(&h).join("\n");
            assert!(told.contains("the previous version runs again"), "{told}");
            assert!(told.contains(again), "{told}");

            // It is back and was not started: the start of the user does that.
            let h = hold_harness().await;
            h.runtime.set_before_start(|| Ok(Some(Back::Down)));
            user(&h, "honeygain").await.unwrap();
            assert!(begun(&h, "honeygain") > 0);
            let told = shown(&h).join("\n");
            assert!(told.contains("the previous version runs again"), "{told}");

            // Behind a fence that is not up it waits for the guard, which hears that the user
            // wants it.
            let h = hold_harness().await;
            h.mgr.stop_service("mysterium").await.unwrap();
            h.fence.set_status(FenceStatus {
                state: "failed".to_owned(),
                ..active_fence_status()
            });
            h.runtime.set_before_start(|| Ok(Some(Back::Guard)));
            let err = user(&h, "mysterium").await.unwrap_err();
            assert!(
                err.contains("The previous version is back, but it was not started:"),
                "{err}"
            );
            assert_eq!(begun(&h, "mysterium"), 0);
            assert!(h.fence.stopped().is_empty(), "the guard may start it");
            // One that runs is not called down.
            h.runtime.set_before_start(|| Ok(Some(Back::Runs)));
            let err = user(&h, "mysterium").await.unwrap_err();
            assert!(
                err.contains("The previous version still runs, but it was not started again:"),
                "{err}"
            );

            // The undo did not finish, so this request starts nothing.
            let h = hold_harness().await;
            h.runtime
                .set_before_start(|| Err(ContainerError::Failed("not undone: why".to_owned())));
            let err = user(&h, "honeygain").await.unwrap_err();
            assert!(err.contains("not undone: why"), "{err}");
            assert_eq!(begun(&h, "honeygain"), 0);
        }
    }

    /// Whether a service is gated comes from the service that was asked for. A container of
    /// another one that holds its name is not started, whatever its labels say.
    #[tokio::test]
    async fn a_container_of_another_service_under_the_name_is_not_started() {
        let h = hold_harness().await;
        h.runtime.change_details("mysterium", 1, |c| {
            c.labels.remove(LABEL_FENCE_GATED);
            c.labels
                .insert(LABEL_SERVICE.to_owned(), "honeygain".to_owned());
        });
        for restart in [false, true] {
            let done = if restart {
                h.mgr.restart_service("mysterium").await
            } else {
                h.mgr.start_service("mysterium").await
            };
            let err = done.unwrap_err();
            assert!(err.contains("was replaced meanwhile. Try again"), "{err}");
        }
        let calls = h.runtime.calls();
        let started = |c: &&String| c.ends_with("start:mysterium:1");
        assert_eq!(calls.iter().filter(started).count(), 0, "{calls:?}");
    }

    /// The fence gets one check between two tries. The second one is for the container of the
    /// first, and a stop by the user in between wins.
    #[tokio::test]
    async fn a_second_try_is_for_the_same_container_and_yields_to_a_stop() {
        for (meanwhile, says) in [
            ("replaced", "was replaced meanwhile. Try again"),
            ("replaced and started", "was replaced meanwhile. Try again"),
            ("stopped", "It was stopped meanwhile"),
        ] {
            let h = hold_harness().await;
            let (locker, runtime) = (h.mgr.locker.clone(), Arc::clone(&h.runtime));
            let mgr = Arc::downgrade(&h.mgr);
            h.fence.set_before_reconcile(move || {
                if locker.try_lock("mysterium").is_err() {
                    return;
                }
                if meanwhile.starts_with("replaced") {
                    runtime.change_details("mysterium", 1, |c| {
                        c.container_id = "newer".to_owned();
                        if meanwhile != "replaced" {
                            c.started_at = "later".to_owned();
                        }
                    });
                } else if let Some(mgr) = mgr.upgrade() {
                    mgr.count_user_stop("mysterium", 1, 1);
                }
            });
            h.runtime.set_off_network(1);
            let err = h.mgr.start_service("mysterium").await.unwrap_err();
            assert!(err.contains(says), "{meanwhile}: {err}");
            let calls = h.runtime.calls();
            assert!(
                !calls.contains(&"start:mysterium:1".to_owned()),
                "{calls:?}"
            );
        }
        // Another one takes the name after the app looked, for any service.
        let h = hold_harness().await;
        let runtime = Arc::clone(&h.runtime);
        h.runtime.set_before_gate(move |_| {
            runtime.change_details("honeygain", 1, |c| c.container_id = "newer".to_owned());
            Box::pin(async {})
        });
        let err = h.mgr.start_service("honeygain").await.unwrap_err();
        assert!(err.contains("was replaced meanwhile. Try again"), "{err}");

        // A stop by the user is what counts there.
        let h = hold_harness().await;
        let before = [1, 2].map(|n| h.mgr.user_stops_of("mysterium", n));
        h.mgr.stop_service("mysterium").await.unwrap();
        let after = [1, 2].map(|n| h.mgr.user_stops_of("mysterium", n));
        assert_eq!(after, [before[0] + 1, before[1]]);
    }

    /// The user removes the service while its start waits for the check of the fence, and the
    /// removal fails after it was noted. The start sees that and changes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_removal_that_fails_ends_a_start_that_waits() {
        let h = hold_harness().await;
        let mgr = Arc::downgrade(&h.mgr);
        h.fence.set_before_reconcile(move || {
            let mgr = mgr.upgrade().unwrap();
            // Between the two tries, not during the first one.
            if mgr.locker.try_lock("mysterium").is_err() {
                return;
            }
            let remove = async { mgr.remove_service("mysterium", false, false).await };
            tokio::task::block_in_place(|| {
                let done = tokio::runtime::Handle::current().block_on(remove);
                done.unwrap_err();
            });
        });
        h.runtime.set_fail_step("remove");
        h.runtime.set_off_network(1);
        let err = h.mgr.start_service("mysterium").await.unwrap_err();
        assert!(err.contains("It was stopped meanwhile"), "{err}");
        assert!(!h.runtime.calls().contains(&"start:mysterium:1".to_owned()));
        assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"]);
    }

    /// `honeygain` with three copies that run only behind the fence, as their label says.
    async fn three_fenced_copies() -> (TestHarness, BTreeMap<String, String>) {
        let h = hold_harness().await;
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        let three = DeployOptions {
            instances: Some(3),
            ..DeployOptions::default()
        };
        let done = h.mgr.deploy_service("honeygain", &vals, three).await;
        done.unwrap();
        for n in 1..=3 {
            h.runtime.change_details("honeygain", n, |c| {
                let gated = (LABEL_FENCE_GATED.to_owned(), "true".to_owned());
                c.labels.extend([gated]);
            });
        }
        (h, vals)
    }

    /// A start of any copy waits for the check of the fence, and the user removes the service or
    /// wants fewer copies meanwhile. The start sees that, whichever step of it fails, also one
    /// before its own copy has its turn, and when it succeeds. A deploy that is refused, by its
    /// checks or by Docker, changes nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_that_waits_sees_what_the_user_does_not_want_any_more() {
        let removal = [
            "plan_removal",
            "open_session",
            "remove_all_proxied",
            "copies",
            "remove_copy",
            "remove",
            "refused",
            "",
        ];
        let fewer = [
            "deploy",
            "open_session",
            "copies",
            "remove_copy",
            "refused",
            "",
        ];
        let removal = removal.map(|step| (step, true, 1));
        let fewer = fewer.map(|step| (step, false, 2));
        let mut cases = tokio::task::JoinSet::new();
        for (step, remove, from) in removal.into_iter().chain(fewer) {
            for copy in from..=3 {
                cases.spawn(a_start_waits_meanwhile(step, remove, 1, copy));
            }
        }
        // A copy that stays is still wanted.
        cases.spawn(a_start_waits_meanwhile("deploy", false, 2, 2));
        while let Some(case) = cases.join_next().await {
            case.unwrap();
        }
    }

    /// One case of [`a_start_that_waits_sees_what_the_user_does_not_want_any_more`].
    /// `step` fails, or none when it is empty. `keep`: how many copies the deploy is for.
    async fn a_start_waits_meanwhile(step: &'static str, remove: bool, keep: u32, copy: u32) {
        let case = format!("{step}, remove {remove}, keep {keep}, copy {copy}");
        let (h, vals) = three_fenced_copies().await;
        let mgr = Arc::downgrade(&h.mgr);
        let runtime = Arc::clone(&h.runtime);
        let of_check = case.clone();
        h.fence.set_before_reconcile(move || {
            let mgr = mgr.upgrade().unwrap();
            // Between the two tries, not during the first one.
            if mgr.locker.try_lock("honeygain").is_err() {
                return;
            }
            if step == "refused" {
                runtime.set_critical(remove);
            } else {
                runtime.set_fail_step(step);
            }
            let image = (step == "refused").then(|| "not an image".to_owned());
            let fewer = DeployOptions {
                instances: Some(keep),
                image,
                ..DeployOptions::default()
            };
            let request = async {
                if remove {
                    mgr.remove_service("honeygain", true, false).await
                } else {
                    let done = mgr.deploy_service("honeygain", &vals, fewer).await;
                    done.map(drop)
                }
            };
            let done =
                tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(request));
            assert_eq!(done.is_ok(), step.is_empty(), "{of_check}: {done:?}");
            runtime.set_fail_step("");
        });
        h.runtime.set_off_network(1);
        let before = h.runtime.calls().len();
        let done = match copy {
            1 => h.mgr.start_service("honeygain").await,
            n => h.mgr.start_service_copy("honeygain", n).await,
        };
        let calls = h.runtime.calls().split_off(before);
        let started = calls.contains(&format!("start:honeygain:{copy}"));
        if ["refused", "deploy"].contains(&step) || !remove && copy <= keep {
            done.expect(&case);
            assert!(started, "{case}: {calls:?}");
        } else {
            let err = done.expect_err(&case);
            assert!(err.contains("It was stopped meanwhile"), "{case}: {err}");
            assert!(!started, "{case}: {calls:?}");
        }
    }

    /// A deploy with fewer copies counts only the copies above the new number.
    #[tokio::test]
    async fn fewer_copies_count_only_those_that_go() {
        let (h, vals) = three_fenced_copies().await;
        let two = DeployOptions {
            instances: Some(2),
            ..DeployOptions::default()
        };
        let before = [1, 2, 3].map(|n| h.mgr.user_stops_of("honeygain", n));
        let done = h.mgr.deploy_service("honeygain", &vals, two).await;
        done.unwrap();
        let after = [1, 2, 3].map(|n| h.mgr.user_stops_of("honeygain", n));
        assert_eq!(after, [before[0], before[1], before[2] + 1]);
    }

    /// Another deploy came while the start waited for the check of the fence, and it did not
    /// finish. The start was for the container before it, so it does not settle that deploy.
    #[tokio::test]
    async fn a_second_try_settles_no_deploy_that_came_meanwhile() {
        for restart in [false, true] {
            let h = hold_harness().await;
            let (locker, runtime) = (h.mgr.locker.clone(), Arc::clone(&h.runtime));
            h.fence.set_before_reconcile(move || {
                // Between the two tries, not during the first one.
                if locker.try_lock("mysterium").is_err() {
                    return;
                }
                runtime.change_details("mysterium", 1, |c| c.container_id = "newer".to_owned());
                runtime.set_before_start(|| Ok(Some(Back::Started)));
            });
            h.runtime.set_off_network(1);
            let done = if restart {
                h.mgr.restart_service("mysterium").await
            } else {
                h.mgr.start_service("mysterium").await
            };
            let err = done.unwrap_err();
            assert!(err.contains("was replaced meanwhile. Try again"), "{err}");
        }
    }

    /// A pass has the service until it recorded what it stopped. A start in between would be
    /// recorded first, and the older "stopped" would stay.
    #[tokio::test]
    async fn a_pass_has_the_service_until_its_stop_is_recorded() {
        let h = hold_harness().await;
        proxied_only(&h, true).await;
        let looks = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (seen, locker) = (Arc::clone(&looks), h.mgr.locker.clone());
        let look = move || {
            let busy = ["honeygain", "mysterium"].map(|slug| locker.try_lock(slug).is_err());
            seen.lock().unwrap().push(busy);
        };
        *h.mgr.before_hold_record.lock().unwrap() = Some(Box::new(look));
        assert!(h.mgr.hold_direct().await.is_empty());
        let looks = looks.lock().unwrap().clone();
        assert_eq!(looks.len(), 3, "{looks:?}");
        assert!(looks.iter().all(|busy| busy.contains(&true)), "{looks:?}");
    }

    /// The check of the fence can start the container itself. Then the one start that the user
    /// asked for is done. When it did not, the second try does it.
    #[tokio::test]
    async fn a_start_by_the_fence_check_is_the_start_that_was_asked_for() {
        for restart in [false, true] {
            for (at, tries) in [("later", 0), ("at the deploy", 1)] {
                let h = hold_harness().await;
                let runtime = Arc::clone(&h.runtime);
                h.fence.set_before_reconcile(move || {
                    runtime.change_details("mysterium", 1, |c| c.started_at = at.to_owned());
                });
                h.runtime.set_off_network(1);
                let before = h.runtime.calls().len();
                if restart {
                    h.mgr.restart_service("mysterium").await.unwrap();
                } else {
                    h.mgr.start_service("mysterium").await.unwrap();
                }
                let calls = h.runtime.calls().split_off(before);
                let sent = calls.iter().filter(|c| c.ends_with("start:mysterium:1"));
                assert_eq!(sent.count(), tries, "{at:?}, restart {restart}: {calls:?}");
            }
        }
    }

    /// The check that repairs a network is about the fence. A service without it gets its error
    /// at once.
    #[tokio::test]
    async fn a_service_without_a_fence_gets_no_second_try() {
        let h = hold_harness().await;
        let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&checks);
        h.fence.set_before_reconcile(move || {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        h.runtime.set_off_network(1);
        let err = h.mgr.start_service("honeygain").await.unwrap_err();
        assert!(err.contains("not on the filtered network"), "{err}");
        assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 0);
        let calls = h.runtime.calls();
        assert!(
            !calls.contains(&"start:honeygain:1".to_owned()),
            "{calls:?}"
        );
    }

    /// `honeygain` runs through `proxy`, or through none with 0.
    fn set_route(app: &DesktopApp, proxy: i64) {
        app.with_store_mut(|store| {
            if proxy == 0 {
                let gone = "DELETE FROM routes WHERE slug = 'honeygain'";
                store.connection().execute(gone, []).unwrap();
                return;
            }
            store
                .connection()
                .execute(
                    "INSERT OR REPLACE INTO routes (slug, proxy_id, created_at) VALUES ('honeygain', ?1, '')",
                    [proxy],
                )
                .unwrap();
        })
        .unwrap();
    }

    fn routes_left(h: &TestHarness) -> i64 {
        let count = "SELECT COUNT(*) FROM runtime_events WHERE event = 'route_left'";
        h.app
            .with_store(|s| s.connection().query_row(count, [], |row| row.get(0)))
            .unwrap()
            .unwrap()
    }

    /// The user agreed to leave one route. With another one, before the deploy or by the time
    /// of its start, nothing runs directly and the user is asked again. Leaving is recorded only
    /// when there was a route to leave.
    #[tokio::test]
    async fn the_consent_is_for_the_route_that_the_user_saw() {
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        for (case, before, during, left) in [
            ("the same", Some(7), None, Some(1)),
            ("none any more", None, None, Some(0)),
            ("none any more meanwhile", Some(7), Some(0), Some(0)),
            ("another one", Some(8), None, None),
            ("another one meanwhile", Some(7), Some(8), None),
        ] {
            let h = setup_real_catalog_harness();
            if let Some(proxy) = before {
                set_route(&h.app, proxy);
            }
            let app = Arc::clone(&h.app);
            h.runtime.set_before_gate(move |_| {
                if let Some(proxy) = during {
                    set_route(&app, proxy);
                }
                Box::pin(async {})
            });
            let deploy = h
                .mgr
                .deploy_service_leaving_route("honeygain", &vals, None, Some(1), 7);
            let done = deploy.await;
            assert_eq!(done.is_ok(), left.is_some(), "{case}: {done:?}");
            assert_eq!(routes_left(&h), left.unwrap_or(0), "{case}");
            let calls = h.runtime.calls();
            let ran = calls.contains(&"deploy:honeygain:1".to_owned());
            assert_eq!(ran, left.is_some(), "{case}: {calls:?}");
            let route = h.app.route_of("honeygain").unwrap();
            let kept = left.is_none().then(|| during.or(before)).flatten();
            assert_eq!(route, kept, "{case}");
            if let Err(err) = done {
                assert!(err.contains("proxy"), "{case}: {err}");
            }
        }
        // Another one takes its place after the start: that one is not removed.
        let h = setup_real_catalog_harness();
        set_route(&h.app, 8);
        let err = lifecycle::clear_route(&h.app, "honeygain", 7).unwrap_err();
        assert!(err.contains("a route through proxy 8 now"), "{err}");
        assert_eq!(h.app.route_of("honeygain"), Ok(Some(8)));
    }

    /// The image is asked for before the copy behind the proxy goes. When the deploy fails after
    /// that, the user is told that this copy is gone, what runs now and what to do.
    #[tokio::test]
    async fn a_route_is_not_left_for_an_image_that_cannot_be_used() {
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        let removal = "remove_all_proxied:honeygain";
        for (usable, removed) in [(false, true), (true, false), (true, true)] {
            let h = setup_real_catalog_harness();
            set_route(&h.app, 7);
            if !usable {
                h.runtime.set_fail_step("pull");
            }
            h.runtime.set_fail_proxied(!removed);
            let app = Arc::clone(&h.app);
            // Another route by the time of the start, so the deploy is refused.
            h.runtime.set_before_gate(move |_| {
                set_route(&app, 8);
                Box::pin(async {})
            });
            let deploy = h
                .mgr
                .deploy_service_leaving_route("honeygain", &vals, None, Some(1), 7);
            let err = deploy.await.unwrap_err();
            let calls = h.runtime.calls();
            let at = |what: &str| calls.iter().position(|c| c.contains(what));
            assert!(at("pull:").is_some(), "{calls:?}");
            assert_eq!(at(removal).is_some(), usable, "{calls:?}");
            if !removed {
                assert!(at("pull:") < at(removal), "{calls:?}");
                assert!(at("deploy:").is_none(), "{calls:?}");
                assert!(err.contains("removal failed"), "{err}");
                assert!(err.contains("may still run, or be stopped"), "{err}");
                assert!(!err.contains("Nothing of it runs now"), "{err}");
                assert!(!err.contains("already taken down"), "{err}");
                assert_eq!(h.app.route_of("honeygain"), Ok(Some(7)));
            } else if usable {
                assert!(at("pull:") < at(removal), "{calls:?}");
                assert!(err.contains("already taken down"), "{err}");
                assert!(err.contains("Nothing of it runs now"), "{err}");
                assert!(err.contains("Deploy honeygain again"), "{err}");
            } else {
                assert!(err.contains("pull failed"), "{err}");
                assert!(err.contains("was not touched"), "{err}");
            }
        }
    }

    /// A routed service with "logins as a file" on, and Docker rejects the login archive on the
    /// move to a direct container. The move removes the proxied copy first and this version does
    /// not bring it back (the set-aside/rollback engine that would is deferred to 4.0.1), so the
    /// guarantee is narrower and must hold: the user is told the copy is down and how to get it
    /// back, no half-made direct container is left behind and no login value leaks into the
    /// message, and the route stays recorded so the service goes on through its proxy.
    #[tokio::test]
    async fn a_rejected_file_login_on_a_move_keeps_the_route_and_leaks_nothing() {
        let pass = sample("hg");
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), pass.clone()),
        ]);
        let h = setup_real_catalog_harness();
        set_route(&h.app, 7);
        // "Logins as a file" is the chosen mode and the build carries the start programs, so the
        // move goes through the file-login path that #1568 turns on.
        let dir = image_updates::app_dir_of(&h.app).unwrap();
        image_updates::update_config_locked(&dir, |cfg| {
            cfg.earner_secrets = Some("file".to_owned());
            Ok(())
        })
        .unwrap();
        h.runtime.set_start_programs(ct::StartPrograms {
            amd64: Some(b"for amd64"),
            arm64: Some(b"for arm64"),
        });
        // Docker rejects the login archive: the deploy fails after the proxied copy is removed.
        h.runtime.set_fail_step("deploy");

        let err = h
            .mgr
            .deploy_service_leaving_route("honeygain", &vals, None, Some(1), 7)
            .await
            .unwrap_err();

        // The move really ran the leave-route path: the proxied copy was removed before the deploy.
        let calls = h.runtime.calls();
        assert!(
            calls.iter().any(|c| c.contains("remove_all_proxied:honeygain")),
            "{calls:?}"
        );

        // 1. The routed copy is reported taken down, with how to get it back (the hint names the
        // proxy: "Deploy honeygain again, directly or through the proxy").
        assert!(err.contains("already taken down"), "{err}");
        assert!(err.contains("Nothing of it runs now"), "{err}");
        assert!(err.contains("Deploy honeygain again"), "{err}");

        // 2. No half-made direct container was left behind, and the login value is nowhere in the
        // message.
        assert!(h.runtime.specs().is_empty(), "a direct container was made");
        assert!(!err.contains(&pass), "the login value leaked: {err}");

        // 3. The route stays recorded and uncleared, so the service goes on through its proxy, and
        // a fresh deploy through that proxy works once Docker accepts the login, carrying the file.
        assert_eq!(h.app.route_of("honeygain"), Ok(Some(7)));
        assert_eq!(routes_left(&h), 0, "the route was cleared on a failed move");
        h.runtime.set_fail_step("");
        h.mgr
            .deploy_service_leaving_route("honeygain", &vals, None, Some(1), 7)
            .await
            .unwrap();
        let spec = h.runtime.specs().pop().expect("a direct container was made");
        assert_eq!(spec.keys_in_file, ["HONEYGAIN_PASSWORD"]);
    }

    /// A container that restarts or is paused is not down, and one that nobody could look at may
    /// run.
    #[tokio::test]
    async fn a_route_that_was_left_says_what_the_direct_container_does() {
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        let h = setup_real_catalog_harness();
        let one = DeployOptions::default();
        h.mgr.deploy_service("honeygain", &vals, one).await.unwrap();
        for (status, says) in [
            ("running", "Its direct container runs."),
            ("restarting", "Its direct container runs."),
            ("paused", "Its direct container runs."),
            ("exited", "Nothing of it runs now."),
            ("created", "Nothing of it runs now."),
        ] {
            let change =
                |c: &mut cashpilot_desktop_app::ContainerDetails| c.status = status.to_owned();
            h.runtime.change_details("honeygain", 1, change);
            let said = h.mgr.left_route_and_failed("honeygain", "why").await;
            assert!(said.contains(says), "{status}: {said}");
        }
        h.runtime
            .set_failure(Some(ContainerError::Failed("no answer".to_owned())));
        let said = h.mgr.left_route_and_failed("honeygain", "why").await;
        assert!(said.contains("It is not known whether"), "{said}");
    }

    /// `honeygain` with two copies, each with its own volume, and the plan that the user confirms.
    async fn two_copies_to_remove() -> (TestHarness, RemovalRequest) {
        let h = setup_real_catalog_harness();
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        let two = DeployOptions {
            instances: Some(2),
            ..DeployOptions::default()
        };
        h.mgr.deploy_service("honeygain", &vals, two).await.unwrap();
        for n in 1..=2 {
            h.runtime.change_details("honeygain", n, |c| {
                c.mounts = vec![MountSpec {
                    source: format!("data-{n}"),
                    target: "/data".to_owned(),
                    read_only: false,
                    kind: "volume".to_owned(),
                }];
            });
        }
        let plan = h.mgr.plan_service_removal("honeygain").await.unwrap();
        let asked = RemovalRequest {
            confirmed: plan.fingerprint,
            check_volumes: Some(vec!["data-1".to_owned()]),
            ..RemovalRequest::default()
        };
        (h, asked)
    }

    fn removals(h: &TestHarness, before: usize) -> Vec<String> {
        let mut calls = h.runtime.calls().split_off(before);
        calls.retain(|c| {
            ["remove", "not_wanted", "delete_data"]
                .iter()
                .any(|w| c.contains(w))
        });
        calls
    }

    /// The service is not what the user was asked about, or nobody asked about its data. Then
    /// nothing is removed, and nothing is noted as unwanted.
    #[tokio::test]
    async fn a_removal_that_was_not_confirmed_changes_nothing() {
        for case in [
            "copy",
            "volume",
            "route",
            "gone",
            "never read",
            "no plan",
            "docker",
        ] {
            let (h, mut asked) = two_copies_to_remove().await;
            let mut says = "changed since you confirmed";
            match case {
                "copy" => {
                    let (held, _g) = h.mgr.locker.try_lock("honeygain").unwrap();
                    let mut spec = DeploySpec::default();
                    spec.slug = "honeygain".to_owned();
                    spec.instance = 3;
                    let gate = ct::open_gate();
                    let none = CancellationToken::new();
                    let more = h.runtime.deploy(&held, &spec, gate, &|_| {}, none);
                    more.await.unwrap();
                }
                "volume" => h.runtime.change_details("honeygain", 2, |c| {
                    c.mounts[0].source = "another".to_owned();
                }),
                "route" => set_route(&h.app, 7),
                "gone" => asked.confirmed = "of a service that had containers".to_owned(),
                "never read" => (asked.confirmed, asked.delete_data) = (String::new(), true),
                "no plan" => {
                    h.runtime.set_fail_step("plan_removal");
                    says = "plan_removal";
                }
                _ => {
                    h.runtime.set_fail_step("open_session");
                    says = "open_session";
                }
            }
            let before = h.runtime.calls().len();
            let done = h.mgr.remove_service_report("honeygain", &asked).await;
            let err = done.unwrap_err();
            assert!(err.contains(says), "{case}: {err}");
            assert_eq!(removals(&h, before), [""; 0], "{case}");
            let row = lifecycle::get_deployment(&h.app, "honeygain").unwrap();
            assert!(row.is_some(), "{case}");
            assert!(h.fence.stopped().is_empty(), "{case}");
        }
    }

    /// From the second look at the plan to the report, one connection to one engine does it all.
    #[tokio::test]
    async fn a_removal_uses_one_session_and_reports_what_stays() {
        let (h, asked) = two_copies_to_remove().await;
        let before = h.runtime.calls().len();
        let report = h.mgr.remove_service_report("honeygain", &asked).await;
        let report = report.unwrap();
        assert_eq!(report.volumes_present, ["data-1"]);
        assert!(report.checked && report.cli == "docker" && report.engine == "fake");
        let calls = h.runtime.calls().split_off(before);
        let sessions: std::collections::BTreeSet<&str> = calls
            .iter()
            .filter_map(|c| c.strip_prefix("session:")?.split(':').next())
            .collect();
        assert_eq!(sessions.len(), 1, "{calls:?}");
        assert!(calls.iter().all(|c| c.contains("session")), "{calls:?}");
        assert!(calls.last().unwrap().contains(":report:data-1"));
        let row = lifecycle::get_deployment(&h.app, "honeygain").unwrap();
        assert!(row.is_none());

        // Without a plan nobody knows what to look for.
        let (h, mut asked) = two_copies_to_remove().await;
        (asked.confirmed, asked.check_volumes) = (String::new(), None);
        let report = h.mgr.remove_service_report("honeygain", &asked).await;
        assert!(!report.unwrap().checked);
    }

    /// The history says what went, also when somebody else had removed the first container.
    #[tokio::test]
    async fn the_history_says_what_a_removal_took() {
        // The catalog does not know the volume of copy 2, so that one stays whatever is answered.
        for (gone, second_has_data, deleted, want) in [
            (&[1][..], false, true, "removed with their data"),
            (&[1], true, true, "some of its stored data is left"),
            (&[1], true, false, "were removed, stored data kept"),
            (&[2], true, true, "container and stored data removed"),
            (&[], false, true, "container and stored data removed"),
            (&[], true, true, "some of its stored data is left"),
            (&[], true, false, "container removed, stored data kept"),
        ] {
            let (h, mut asked) = two_copies_to_remove().await;
            if !second_has_data {
                h.runtime
                    .change_details("honeygain", 2, |c| c.mounts.clear());
            }
            for n in gone {
                h.runtime.vanish("honeygain", *n);
            }
            let plan = h.mgr.plan_service_removal("honeygain").await.unwrap();
            (asked.confirmed, asked.delete_data) = (plan.fingerprint.clone(), deleted);
            let done = h.mgr.remove_service_report("honeygain", &asked).await;
            done.unwrap();
            let last = "SELECT detail FROM runtime_events WHERE event = 'removed'";
            let read = |s: &mut cashpilot_store_desktop::Store| -> String {
                s.connection().query_row(last, [], |r| r.get(0)).unwrap()
            };
            let said = h.app.with_store_mut(read).unwrap();
            assert!(
                said.contains(want),
                "{gone:?}, {second_has_data}, {deleted}: {said}"
            );
            let left = removed_detail(&plan, gone == [1], true, true);
            assert!(left.contains("is left"), "{left}");
        }
        // Nothing was there, so nothing was removed.
        let none = removed_detail(&RemovalPlan::default(), true, true, false);
        assert!(none.contains("the row is cleared"), "{none}");
    }

    /// The filter says that it is not on. The user reads why once, and nothing moves.
    #[tokio::test]
    async fn an_isolation_that_did_not_come_on_is_told_once() {
        let h = setup_real_catalog_harness();
        h.fence.refuse_to_become_active();
        told(&h);
        let why = h.mgr.enable_isolation().await.unwrap_err();
        assert!(why.contains("did not become active"), "{why}");
        assert_eq!(told(&h), [("isolation".to_owned(), why)]);
    }

    /// Whatever is answered, the data of a service with a route stays.
    #[tokio::test]
    async fn the_data_of_a_routed_service_stays() {
        for routed in [false, true] {
            let (h, mut asked) = two_copies_to_remove().await;
            if routed {
                set_route(&h.app, 7);
            }
            let plan = h.mgr.plan_service_removal("honeygain").await.unwrap();
            assert_eq!(plan.routed, routed);
            // The user confirmed it without the route, or with it.
            assert_eq!(plan.fingerprint != asked.confirmed, routed);
            asked.confirmed = plan.fingerprint;
            asked.delete_data = true;
            let before = h.runtime.calls().len();
            let done = h.mgr.remove_service_report("honeygain", &asked).await;
            done.unwrap();
            let deleted = removals(&h, before).contains(&"delete_data:honeygain".to_owned());
            assert_eq!(deleted, !routed);
        }
    }

    /// The containers are gone already, for example with the docker command. A removal is how the
    /// user says that this is for good, so the row goes, with the copies through a proxy.
    #[tokio::test]
    async fn a_service_without_a_container_leaves_the_dashboard() {
        let h = setup_real_catalog_harness();
        lifecycle::upsert_deployment(
            &h.app,
            "honeygain",
            "x",
            "n",
            "i",
            "missing",
            "docker",
            "",
            1,
        )
        .unwrap();
        let copies = |h: &TestHarness| -> i64 {
            let count = "SELECT COUNT(*) FROM proxied_copies";
            let read = |s: &mut cashpilot_store_desktop::Store| {
                s.connection().query_row(count, [], |r| r.get(0)).unwrap()
            };
            h.app.with_store_mut(read).unwrap()
        };
        lifecycle::write(&h.app, "seed", |tx| {
            tx.execute_batch(
                "INSERT INTO proxied_copies (proxy_id, slug, created_at) VALUES (7, 'honeygain', ''), (7, 'other', '');",
            )
        })
        .unwrap();
        assert_eq!(copies(&h), 2);
        let plan = h.mgr.plan_service_removal("honeygain").await;
        assert!(plan.unwrap_err().contains("has no container"));
        let asked = RemovalRequest::default();
        let done = h.mgr.remove_service_report("honeygain", &asked).await;
        done.unwrap();
        let row = lifecycle::get_deployment(&h.app, "honeygain").unwrap();
        assert!(row.is_none());
        assert_eq!(copies(&h), 1);
    }

    /// What the runtime has to say is shown after a removal, a scale-down, and a start that fails.
    #[tokio::test]
    async fn warnings_are_shown_after_a_removal_and_a_failed_start() {
        let h = hold_harness().await;
        h.runtime.warn("one is left");
        h.mgr
            .remove_service("honeygain", false, false)
            .await
            .unwrap();
        assert_eq!(shown(&h), ["one is left"]);

        let h = hold_harness().await;
        let runtime = Arc::downgrade(&h.runtime);
        h.runtime.set_before_start(move || {
            let runtime = runtime.upgrade().unwrap();
            runtime.set_failure(Some(ContainerError::Failed("no answer".to_owned())));
            Ok(None)
        });
        h.runtime.warn("the note stays");
        h.mgr.start_service("honeygain").await.unwrap_err();
        assert_eq!(shown(&h), ["the note stays"]);
    }

    /// The engine hears that the user does not want a copy before that copy is removed, so that
    /// nothing starts it again. When that cannot be noted, the removal is carried out all the
    /// same, and the user is told afterwards.
    #[tokio::test]
    async fn a_removal_is_noted_before_it_begins() {
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        let deploy = |n: u32| DeployOptions {
            instances: Some(n),
            ..DeployOptions::default()
        };
        for (scale_down, fails) in [(true, false), (true, true), (false, false), (false, true)] {
            let h = setup_real_catalog_harness();
            h.mgr
                .deploy_service("honeygain", &vals, deploy(2))
                .await
                .unwrap();
            h.runtime.set_fail_not_wanted(fails);
            let done = if scale_down {
                h.mgr
                    .deploy_service("honeygain", &vals, deploy(1))
                    .await
                    .map(drop)
            } else {
                h.mgr.remove_service("honeygain", false, false).await
            };
            let calls = h.runtime.calls();
            let at = |what: &str| calls.iter().position(|c| c.contains(what));
            assert!(
                at(":not_wanted:honeygain:2:gated=false").is_some(),
                "{calls:?}"
            );
            match done {
                Err(told) if fails => assert!(told.contains("cannot note it"), "{told}"),
                done => assert!(done.is_ok() && !fails, "{done:?}"),
            }
            assert!(at(":not_wanted:honeygain:2") < at(":remove_copy:honeygain:2"));
            let primary = at(":not_wanted:honeygain:1");
            assert_eq!(primary.is_some(), !scale_down, "{calls:?}");
            assert!(primary <= at(":remove:honeygain"), "{calls:?}");
        }
    }

    /// A copy cannot be removed. The guard of the fence is told about each of them all the same.
    #[tokio::test]
    async fn a_removal_that_stops_halfway_is_noted_for_every_copy() {
        for step in ["remove_copy", "remove"] {
            let (h, _) = three_fenced_copies().await;
            h.runtime.set_fail_step(step);
            let before = h.runtime.calls().len();
            let done = h.mgr.remove_service("honeygain", false, false).await;
            done.unwrap_err();
            let calls = h.runtime.calls().split_off(before);
            for n in 1..=3 {
                let noted = format!(":not_wanted:honeygain:{n}:");
                assert!(
                    calls.iter().any(|c| c.contains(&noted)),
                    "{step}, {n}: {calls:?}"
                );
            }
        }
    }

    /// The route stays after the start: a service with a route may not run directly, so its new
    /// container is stopped again, and the answer says what runs now.
    #[tokio::test]
    async fn a_route_that_stays_stops_the_direct_container_again() {
        let vals = BTreeMap::from([
            ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
            ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
        ]);
        for (stops_fail, says, status) in [
            (false, "it does not run now", "exited"),
            (
                true,
                "it may run from this computer's own IP now",
                "running",
            ),
        ] {
            let h = setup_real_catalog_harness();
            set_route(&h.app, 7);
            let keep = "CREATE TEMP TRIGGER keep BEFORE DELETE ON routes
                        BEGIN SELECT RAISE(ABORT, 'store is full'); END;";
            h.app
                .with_store(|s| s.connection().execute_batch(keep).unwrap())
                .unwrap();
            h.runtime.set_fail_stops(stops_fail);
            let err = h
                .mgr
                .deploy_service_leaving_route("honeygain", &vals, None, Some(2), 7)
                .await
                .unwrap_err();
            assert!(err.contains(says), "{err}");
            assert!(err.contains("store is full"), "{err}");
            assert_eq!(routes_left(&h), 0);
            assert_eq!(h.app.route_of("honeygain"), Ok(Some(7)));
            let cancel = CancellationToken::new();
            let now = h.runtime.inspect("honeygain", 1, cancel).await.unwrap();
            assert_eq!(h.runtime.stop_wants(), [Some(now.container_id.clone())]);
            assert_eq!(now.status, status);
            let calls = h.runtime.calls();
            assert!(
                !calls.contains(&"deploy:honeygain:2".to_owned()),
                "{calls:?}"
            );
        }
    }

    /// Go Deploy (services/manager.go:672-678): once the direct primary runs, the route is
    /// gone, so a later copy failure does not leave a route that says the service runs
    /// through a proxy.
    #[tokio::test]
    async fn a_copy_failure_after_a_cutover_leaves_no_route() {
        let wrapped = std::sync::Mutex::new(None::<Arc<UndoingRuntime>>);
        let h = setup_real_catalog_harness_with(Some(&|inner| {
            let rt = Arc::new(UndoingRuntime {
                inner,
                undo: std::sync::atomic::AtomicBool::new(false),
                deploys: std::sync::atomic::AtomicUsize::new(0),
                leave_volumes: std::sync::atomic::AtomicBool::new(false),
                fail_copies: std::sync::atomic::AtomicBool::new(false),
            });
            *wrapped.lock().unwrap() = Some(rt.clone());
            rt
        }));
        let rt = wrapped.lock().unwrap().clone().unwrap();
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        let routes = || -> i64 {
            h.app
                .with_store(|store| {
                    store
                        .connection()
                        .query_row(
                            "SELECT COUNT(*) FROM routes WHERE slug = 'honeygain'",
                            [],
                            |row| row.get(0),
                        )
                        .unwrap()
                })
                .unwrap()
        };
        h.app
            .with_store_mut(|store| {
                store
                    .connection()
                    .execute(
                        "INSERT INTO routes (slug, proxy_id, created_at) VALUES ('honeygain', 7, '2026-12-16T00:00:00Z')",
                        [],
                    )
                    .unwrap();
            })
            .unwrap();
        assert_eq!(routes(), 1);
        rt.fail_copies
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let err = h
            .mgr
            .deploy_service_leaving_route("honeygain", &vals, None, Some(2), 7)
            .await
            .unwrap_err();
        assert!(err.contains("copy start failed"), "{err}");
        assert_eq!(routes(), 0);
        let live = h.runtime.list(CancellationToken::new()).await.unwrap();
        assert!(
            live.iter()
                .any(|c| c.slug == "honeygain" && c.instance == 1),
            "the primary runs: {live:?}"
        );
    }

    /// Go Remove (services/manager.go:1060-1073, app.go:2034-2038): a copy that went while
    /// its volume stayed on disk does not stop the removal. The other copies and the
    /// primary go, the record goes, and the answer names the volume left.
    #[tokio::test]
    async fn remove_goes_on_after_a_copy_volume_stays() {
        let wrapped = std::sync::Mutex::new(None::<Arc<UndoingRuntime>>);
        let h = setup_real_catalog_harness_with(Some(&|inner| {
            let rt = Arc::new(UndoingRuntime {
                inner,
                undo: std::sync::atomic::AtomicBool::new(false),
                deploys: std::sync::atomic::AtomicUsize::new(0),
                leave_volumes: std::sync::atomic::AtomicBool::new(false),
                fail_copies: std::sync::atomic::AtomicBool::new(false),
            });
            *wrapped.lock().unwrap() = Some(rt.clone());
            rt
        }));
        let rt = wrapped.lock().unwrap().clone().unwrap();
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        h.mgr
            .deploy_service(
                "honeygain",
                &vals,
                DeployOptions {
                    instances: Some(3),
                    ..DeployOptions::default()
                },
            )
            .await
            .unwrap();
        rt.leave_volumes
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let err = h
            .mgr
            .remove_service("honeygain", true, false)
            .await
            .unwrap_err();
        assert!(
            err.contains("could not delete volume honeygain-copy2"),
            "{err}"
        );
        assert!(
            err.contains("could not delete volume honeygain-copy3"),
            "{err}"
        );
        assert!(
            err.contains("volume main (in use) could not be deleted"),
            "{err}"
        );
        assert!(
            lifecycle::get_deployment(&h.app, "honeygain")
                .unwrap()
                .is_none()
        );
        let left = h.runtime.list(CancellationToken::new()).await.unwrap();
        assert!(
            left.iter().all(|c| c.slug != "honeygain"),
            "every copy and the primary went: {left:?}"
        );
    }

    /// R4-2 (Go app_image_updates.go:291-293 `errors.As(err, &undone)` and
    /// imageupdates.go:241-262): the engine undid the update, so `update_service`, through
    /// the real `deploy_service` error path, records `rolled_back`, holds the build, and
    /// the next run leaves it alone. Reading another text of the error recorded
    /// `failed` and redeployed every run.
    #[tokio::test]
    async fn r4_2_real_catalog_undone_update_is_rolled_back_and_held() {
        let undoing = std::sync::Mutex::new(None::<Arc<UndoingRuntime>>);
        let h = setup_real_catalog_harness_with(Some(&|inner| {
            let rt = Arc::new(UndoingRuntime {
                inner,
                undo: std::sync::atomic::AtomicBool::new(false),
                deploys: std::sync::atomic::AtomicUsize::new(0),
                leave_volumes: std::sync::atomic::AtomicBool::new(false),
                fail_copies: std::sync::atomic::AtomicBool::new(false),
            });
            *undoing.lock().unwrap() = Some(rt.clone());
            rt
        }));
        let rt = undoing.lock().unwrap().clone().unwrap();
        let mut vals = BTreeMap::new();
        vals.insert("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned());
        vals.insert("HONEYGAIN_PASSWORD".to_owned(), sample("hg"));
        h.mgr
            .deploy_service("honeygain", &vals, DeployOptions::default())
            .await
            .unwrap();
        h.mgr
            .save_image_updates(MODE_AUTO, 0, &BTreeMap::new())
            .unwrap();
        h.runtime.set_digests(
            "honeygain/honeygain:0.9.0",
            None,
            Some("sha256:badbuild".to_owned()),
        );
        let err = ContainerError::Failed(format!("{IMAGE_UPDATE_UNDONE_PREFIX}x"));
        assert!(
            cashpilot_docker_engine::is_image_update_undone(&err),
            "the wrapper fails the engine's way"
        );
        rt.undo.store(true, std::sync::atomic::Ordering::SeqCst);
        h.no_drift("honeygain").await;

        let before = rt.deploys.load(std::sync::atomic::Ordering::SeqCst);
        let outcomes = h.mgr.run_image_updates(true).await.unwrap();
        assert_eq!(
            outcomes.get("honeygain").map(String::as_str),
            Some(RESULT_ROLLED_BACK)
        );
        assert_eq!(
            rt.deploys.load(std::sync::atomic::Ordering::SeqCst),
            before + 1
        );
        let view = h.mgr.get_image_updates().unwrap();
        let row = view.history.iter().find(|r| r.slug == "honeygain").unwrap();
        assert_eq!(row.result, RESULT_ROLLED_BACK);
        assert!(
            row.detail.starts_with("The new build stopped"),
            "{}",
            row.detail
        );

        // The same build is held: no second deploy, even after a restart of the app's
        // memory (the history row alone holds it, Go imageupdates.go:216-226).
        let outcomes = h.mgr.run_image_updates(true).await.unwrap();
        assert_eq!(
            outcomes.get("honeygain").map(String::as_str),
            Some(RESULT_HELD)
        );
        h.mgr.update_holds.lock().unwrap().clear();
        let outcomes = h.mgr.run_image_updates(true).await.unwrap();
        assert_eq!(
            outcomes.get("honeygain").map(String::as_str),
            Some(RESULT_HELD)
        );
        assert_eq!(
            rt.deploys.load(std::sync::atomic::Ordering::SeqCst),
            before + 1,
            "a rolled-back build is never redeployed"
        );
    }

    /// R3-m7: enable_isolation resolves a custom service as a deploy does.
    #[tokio::test]
    async fn r3_m7_enable_isolation_moves_custom_services() {
        let h = setup_real_catalog_harness();
        let view = h
            .mgr
            .save_custom_service(
                "",
                &CustomDefinition {
                    name: "My Custom".to_owned(),
                    image: "ghcr.io/example/worker:1.0".to_owned(),
                    ..CustomDefinition::default()
                },
            )
            .unwrap();
        h.fence.set_status(FenceStatus {
            mode: "off".to_owned(),
            setting: "auto".to_owned(),
            outside: vec![view.slug.clone()],
            ..FenceStatus::default()
        });
        // A fresh start: the overlay is not loaded yet, the saved definition is.
        h.mgr.catalog_provider().set_custom(Vec::new());
        let iso = h.mgr.enable_isolation().await.unwrap();
        assert_eq!(iso.moved, vec![view.slug.clone()], "{:?}", iso.failed);
        h.fence.set_status(FenceStatus {
            mode: "off".to_owned(),
            setting: "auto".to_owned(),
            outside: vec!["nobody".to_owned()],
            ..FenceStatus::default()
        });
        let iso = h.mgr.enable_isolation().await.unwrap();
        let left = cashpilot_desktop_app::i18n::t("en", "go.app.isolation.unknownService", &[]);
        assert_eq!(iso.failed.get("nobody"), Some(&left));
    }

    /// The errors shown about containers so far.
    fn shown(h: &TestHarness) -> Vec<String> {
        let events = h.shown.events().into_iter();
        let about = events.filter_map(|e| match e {
            AppEvent::Error { scope, error } if scope == "containers" => Some(error),
            _ => None,
        });
        about.collect()
    }

    /// Between two tries the container started, but Docker did not say when it had started
    /// before. Another restart could cut off the first one, so there is none.
    #[tokio::test]
    async fn a_second_try_needs_the_last_start_of_both_looks() {
        for (before, after) in [("", "later"), ("at the deploy", ""), ("", "")] {
            let h = hold_harness().await;
            h.runtime
                .change_details("mysterium", 1, |c| c.started_at = before.to_owned());
            let runtime = Arc::clone(&h.runtime);
            h.fence.set_before_reconcile(move || {
                runtime.change_details("mysterium", 1, |c| c.started_at = after.to_owned());
            });
            h.runtime.set_off_network(1);
            let err = h.mgr.restart_service("mysterium").await.unwrap_err();
            assert!(err.contains("when it was started last"), "{err}");
            let calls = h.runtime.calls();
            assert!(
                !calls.contains(&"restart:mysterium:1".to_owned()),
                "{calls:?}"
            );
        }
    }

    /// It started between two tries and ended at once. That is told, and it does not count as
    /// running.
    #[tokio::test]
    async fn a_start_that_ended_again_is_not_running() {
        let h = hold_harness().await;
        let runtime = Arc::clone(&h.runtime);
        h.fence.set_before_reconcile(move || {
            runtime.change_details("mysterium", 1, |c| {
                c.started_at = "later".to_owned();
                c.status = "exited".to_owned();
            });
        });
        lifecycle::update_deployment_status(&h.app, "mysterium", "stopped").unwrap();
        h.runtime.set_off_network(1);
        let err = h.mgr.restart_service("mysterium").await.unwrap_err();
        assert!(err.contains("does not run any more"), "{err}");
        let row = lifecycle::get_deployment(&h.app, "mysterium").unwrap();
        assert_eq!(row.unwrap().status, "stopped");
    }

    /// A deploy reads the definition of a custom service when it has the service, not before.
    #[tokio::test]
    async fn a_deploy_reads_a_definition_when_it_has_the_service() {
        let h = setup_real_catalog_harness();
        let mine = CustomDefinition {
            name: "Mine".to_owned(),
            image: "ghcr.io/example/worker:1.0".to_owned(),
            ..CustomDefinition::default()
        };
        let slug = h.mgr.save_custom_service("", &mine).unwrap().slug;
        h.mgr.catalog_provider().set_custom(Vec::new());
        let deploy = async || {
            let none = BTreeMap::new();
            let opts = DeployOptions::default();
            h.mgr.deploy_service(&slug, &none, opts).await
        };
        let busy = h.mgr.locker.try_lock(&slug).unwrap();
        tokio::time::pause();
        deploy().await.unwrap_err();
        tokio::time::resume();
        assert!(h.mgr.get_service(&slug).is_err(), "read too early");
        drop(busy);
        deploy().await.unwrap();
        assert!(h.mgr.get_service(&slug).is_ok());
    }

    /// What the runtime could not finish after a step that is done is shown once, after each
    /// kind of step.
    #[tokio::test]
    async fn a_warning_of_the_runtime_is_shown_once() {
        let h = hold_harness().await;
        for what in ["start", "stop", "deploy", "hold"] {
            h.runtime.warn(what);
            for _ in 0..2 {
                match what {
                    "start" => h.mgr.start_service("honeygain").await.unwrap(),
                    "stop" => h.mgr.stop_service("honeygain").await.unwrap(),
                    "deploy" => {
                        let none = BTreeMap::new();
                        let opts = DeployOptions::default();
                        h.mgr
                            .deploy_service("mysterium", &none, opts)
                            .await
                            .unwrap();
                    }
                    _ => drop(h.mgr.hold_direct().await),
                }
            }
            assert_eq!(shown(&h), [what]);
            h.shown.clear();
        }
    }

    /// What the runtime could not do is shown for a deploy that fails, too.
    #[tokio::test]
    async fn a_warning_is_shown_when_the_deploy_fails() {
        let h = hold_harness().await;
        for copies in [1, 2] {
            let runtime = Arc::clone(&h.runtime);
            h.runtime.set_before_gate(move |call| {
                if call.ends_with(&format!(":{copies}")) {
                    runtime.warn("a note stays");
                    runtime.set_failure(Some(ContainerError::Failed("no".to_owned())));
                }
                Box::pin(async {})
            });
            let vals = BTreeMap::from([
                ("HONEYGAIN_EMAIL".to_owned(), "a@example.com".to_owned()),
                ("HONEYGAIN_PASSWORD".to_owned(), sample("hg")),
            ]);
            let opts = DeployOptions::default();
            let done = h.mgr.deploy_service("honeygain", &vals, opts).await;
            assert!(done.is_err());
            assert_eq!(shown(&h), ["a note stays"], "copy {copies}");
            h.shown.clear();
            h.runtime.set_failure(None);
        }
    }

    /// The note of an earlier stop could not be removed when the user started the container. The
    /// next pass removes it, unless the user stopped the container since.
    #[tokio::test]
    async fn a_note_that_stayed_is_removed_by_a_later_pass() {
        for stopped_since in [false, true] {
            let h = hold_harness().await;
            h.mgr.stop_service("mysterium").await.unwrap();
            assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"]);
            h.mgr.wanted_by_user("mysterium", 1);
            assert!(h.fence.stopped().is_empty());
            h.fence.mark_stopped("cashpilot-mysterium", true).unwrap();
            let full = FirewallError::Unsupported("disk full".to_owned());
            h.fence.set_failure(Some(full));
            h.mgr.wanted_by_user("mysterium", 1);
            h.mgr.hold_direct().await;
            assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"]);
            h.fence.set_failure(None);
            // Not while somebody else works on the service.
            let lock = h.mgr.locker.try_lock("mysterium").unwrap();
            h.mgr.clear_still_noted();
            assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"]);
            drop(lock);
            if stopped_since {
                h.mgr.stop_service("mysterium").await.unwrap();
            }
            h.mgr.hold_direct().await;
            assert_eq!(h.fence.stopped().is_empty(), !stopped_since);
        }
    }

    /// The note of an earlier stop could not be removed at the user's start. A later stop of the
    /// hold, or a later start, is the newer wish: no later pass changes what it noted.
    #[tokio::test]
    async fn a_newer_wish_ends_the_retry_of_an_older_one() {
        for held in [true, false] {
            let h = hold_harness().await;
            h.fence.mark_stopped("cashpilot-mysterium", true).unwrap();
            let full = FirewallError::Unsupported("disk full".to_owned());
            h.fence.set_failure(Some(full));
            h.mgr.wanted_by_user("mysterium", 1);
            assert!(!h.mgr.lock_still_noted().is_empty());
            h.fence.set_failure(None);
            if held {
                proxied_only(&h, true).await;
                h.mgr.hold_direct_pass(h.runtime.as_ref()).await;
                assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"]);
            } else {
                h.mgr.wanted_by_user("mysterium", 1);
                h.fence.mark_stopped("cashpilot-mysterium", true).unwrap();
            }
            h.mgr.hold_direct().await;
            assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"], "{held}");
        }
    }

    /// The note of an earlier stop could not be removed, and then the user stops or removes the
    /// container, which cannot be saved either. That counts all the same: no later pass takes it
    /// back.
    #[tokio::test]
    async fn a_newer_stop_that_cannot_be_saved_ends_the_retry_too() {
        for remove in [false, true] {
            let h = hold_harness().await;
            h.fence.mark_stopped("cashpilot-mysterium", true).unwrap();
            let full = FirewallError::Unsupported("disk full".to_owned());
            h.fence.set_failure(Some(full));
            h.mgr.wanted_by_user("mysterium", 1);
            assert!(!h.mgr.lock_still_noted().is_empty());
            if remove {
                h.runtime.set_fail_step("remove");
                let done = h.mgr.remove_service("mysterium", false, false).await;
                done.unwrap_err();
            } else {
                h.mgr.stop_service("mysterium").await.unwrap_err();
            }
            h.fence.set_failure(None);
            h.mgr.hold_direct().await;
            assert_eq!(h.fence.stopped(), ["cashpilot-mysterium"], "{remove}");
        }
    }

    /// The user starts a container, and the fence cannot forget that it was stopped. It runs,
    /// and the user is told what follows from that.
    #[tokio::test]
    async fn a_start_whose_note_stays_is_told() {
        let h = hold_harness().await;
        let full = FirewallError::Unsupported("disk full".to_owned());
        h.fence.set_failure(Some(full));
        h.mgr.start_service("honeygain").await.unwrap();
        let shown = shown(&h);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert!(shown[0].contains("stays down after a crash"), "{shown:?}");
    }

    /// Another process changes a service. The user waits for that, and the app's own passes leave
    /// the service alone.
    #[tokio::test]
    async fn a_change_of_another_process_is_waited_for() {
        let h = hold_harness().await;
        let theirs = SlugLocker::in_folder(&h._tmp.path().join("app"));
        let long = CancellationToken::new();
        let before = h.runtime.calls().len();
        // By name: a stop is refused while the other one works, and a pass does not touch it.
        tokio::time::pause();
        let held = theirs.try_lock("honeygain").unwrap();
        for done in [
            h.mgr.stop_service("honeygain").await,
            h.mgr.start_service("honeygain").await,
            h.mgr.restart_service("honeygain").await,
            h.mgr.stop_service_copy("honeygain", 2).await,
            h.mgr.remove_service("honeygain", false, false).await,
        ] {
            assert!(
                done.unwrap_err()
                    .contains("is still running. Nothing was changed")
            );
        }
        let form = BTreeMap::new();
        let again = h
            .mgr
            .deploy_service("honeygain", &form, DeployOptions::default());
        assert!(
            again
                .await
                .unwrap_err()
                .contains("is still running. Nothing was changed")
        );
        h.mgr.hold_direct().await;
        let calls = h.runtime.calls().split_off(before);
        // A plan only reads.
        let changes = |c: &&String| c.contains("honeygain") && !c.starts_with("plan_removal:");
        assert_eq!(calls.iter().find(changes), None, "{calls:?}");
        // It ends in time, and the change that waited is made.
        let (done, ()) = tokio::join!(h.mgr.stop_service("honeygain"), async {
            tokio::time::sleep(USER_WAIT - Duration::from_secs(10)).await;
            drop(held);
        });
        done.unwrap();
        // The app closes: the wait ends at once.
        let _held = theirs.lock("honeygain", USER_WAIT, &long).await.unwrap();
        let started = tokio::time::Instant::now();
        h.app.cancel();
        h.mgr.stop_service("honeygain").await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// A stop that never ends does not keep the service for ever, and is not cut off either: it is
    /// told to end.
    #[tokio::test]
    async fn a_hold_that_hangs_gives_the_service_back() {
        let h = hold_harness().await;
        proxied_only(&h, true).await;
        h.runtime.set_before_gate(|call| {
            Box::pin(async move {
                if call == "stop_direct:honeygain" {
                    std::future::pending::<()>().await;
                }
            })
        });
        tokio::time::pause();
        let done = tokio::time::timeout(Duration::from_secs(3600), h.mgr.hold_direct()).await;
        let left = done.expect("the hold hangs");
        // The app runs, so it does not say that it closes.
        let named = |s: &String| s.contains("honeygain") && s.contains("took longer than");
        assert!(left.iter().any(named), "{left:?}");
        assert!(h.mgr.locker.try_lock("honeygain").is_ok());
    }

    /// Every change of the database waits while another process has it for longer than SQLite's own
    /// wait, and so none is lost.
    #[tokio::test]
    async fn every_write_waits_for_another_process() {
        let h = setup_harness();
        let app = Arc::clone(&h.app);
        let update = ImageUpdateRecord {
            slug: "pawns".to_owned(),
            result: RESULT_UPDATED.to_owned(),
            ..ImageUpdateRecord::default()
        };
        let custom = CustomDefinition {
            name: "Mine".to_owned(),
            image: "example/mine:1".to_owned(),
            ..CustomDefinition::default()
        };
        let made = std::cell::RefCell::new(String::new());
        let db = h
            .app
            .with_store(|store| store.connection().path().unwrap().to_owned())
            .unwrap();
        let rows = |sql: &str| -> i64 {
            h.app
                .with_store(|s| s.connection().query_row(sql, [], |r| r.get(0)).unwrap())
                .unwrap()
        };
        type Write<'a> = Box<dyn Fn() -> Result<(), String> + 'a>;
        let writes: Vec<(&str, Write<'_>)> = vec![
            (
                "SELECT count(*) FROM deployments WHERE slug = 'pawns'",
                Box::new(|| {
                    lifecycle::upsert_deployment(
                        &app, "pawns", "id", "n", "i", "running", "docker", "", 1,
                    )
                    .map(drop)
                }),
            ),
            (
                "SELECT count(*) FROM deployments WHERE status = 'exited'",
                Box::new(|| lifecycle::update_deployment_status(&app, "pawns", "exited")),
            ),
            (
                "SELECT count(*) FROM runtime_events WHERE event = 'stopped'",
                Box::new(|| {
                    lifecycle::record_runtime_event(&app, "pawns", "stopped", "");
                    Ok(())
                }),
            ),
            (
                "SELECT count(*) FROM removed_services WHERE slug = 'pawns'",
                Box::new(|| lifecycle::delete_deployment_record(&app, "pawns")),
            ),
            (
                "SELECT count(*) = 0 FROM routes",
                Box::new(|| lifecycle::clear_route(&app, "pawns", 1).map(drop)),
            ),
            (
                "SELECT count(*) FROM image_updates WHERE cleared = 0",
                Box::new(|| image_updates::record(&app, &update)),
            ),
            (
                "SELECT count(*) FROM image_updates WHERE cleared = 1",
                Box::new(|| image_updates::clear_image_updates(&app, "pawns")),
            ),
            (
                "SELECT count(*) FROM custom_services WHERE deleted = 0",
                Box::new(|| {
                    let saved = catalog_ops::save_custom_definition(&app, "", &custom)?;
                    *made.borrow_mut() = saved.0;
                    Ok(())
                }),
            ),
            (
                "SELECT count(*) FROM runtime_events WHERE event = 'custom_updated'",
                Box::new(|| {
                    catalog_ops::save_custom_definition(&app, &made.borrow(), &custom).map(drop)
                }),
            ),
            (
                "SELECT count(*) FROM custom_services WHERE deleted = 1",
                Box::new(|| catalog_ops::soft_delete_custom_definition(&app, &made.borrow())),
            ),
        ];
        for (sql, write) in writes {
            // The other process: it has the database before this write begins.
            let other = rusqlite::Connection::open(&db).unwrap();
            other.busy_timeout(Duration::from_secs(5)).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            std::thread::scope(|all| {
                all.spawn(move || {
                    std::thread::sleep(Duration::from_millis(600));
                    other.execute_batch("ROLLBACK").unwrap();
                });
                write().unwrap_or_else(|e| panic!("{sql}: {e}"));
            });
            assert_eq!(rows(sql), 1, "{sql}");
        }
    }

    /// A row and what belongs to it are saved together or not at all.
    #[tokio::test]
    async fn a_removal_that_cannot_be_noted_keeps_the_row() {
        let h = setup_harness();
        lifecycle::upsert_deployment(&h.app, "pawns", "id", "n", "i", "running", "docker", "", 1)
            .unwrap();
        h.app
            .with_store(|store| {
                store.connection().execute_batch(
                    "CREATE TRIGGER full BEFORE INSERT ON removed_services
                     BEGIN SELECT RAISE(ABORT, 'full'); END",
                )
            })
            .unwrap()
            .unwrap();
        lifecycle::delete_deployment_record(&h.app, "pawns").unwrap_err();
        assert!(
            lifecycle::get_deployment(&h.app, "pawns")
                .unwrap()
                .is_some()
        );
    }
}
