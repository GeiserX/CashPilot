//! Async container runtime engine trait, unavailable stub, and gated fake.
//!
//! Covers B19b (Docker engine, lifecycle, drift, GPU, image updates), B19c (proxies,
//! isolation networks), B19f (Secure VM), and B19i (usage stats, runtime events).

use crate::engine_state::DockerEvidence;
use crate::i18n::say;
use crate::traits::removal::{RemovalPlan, RemovalResult};
#[cfg(any(test, feature = "fakes"))]
use crate::traits::removal::{TakenContainer, TakenMount, TakenRole};
use crate::traits::{BoxFuture, FilteredNetwork, LanFence};
use crate::{Back, Recovery};
use cashpilot_desktop_runtime::service_lock::{
    LockError, POLL_INTERVAL, ServiceLock, ServiceLocks,
};
pub use cashpilot_desktop_runtime::start_program::StartPrograms;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(any(test, feature = "fakes"))]
use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
#[cfg(any(test, feature = "fakes"))]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Snapshot of the container engine's availability (matches Go `runtime.Status`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub available: bool,
    pub native_available: bool,
    #[serde(default)]
    pub native_services: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub setup_task: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub tools: BTreeMap<String, String>,
    /// What the look at Docker saw, for [`Self::judge`]. The window does not get it.
    #[serde(skip)]
    pub seen: Option<DockerEvidence>,
}

/// What a deploy did with the wallet that a service keeps in a file (Go `runtime.WalletResult`).
/// Go also gives the words of a new wallet here. They are left out, so that no answer, event or
/// log can hold them: [`ContainerRuntime::read_wallet_words`] is the one way to them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WalletReport {
    /// This deploy wrote the wallet into its file.
    pub created: bool,
    /// The wallet is a new one, which nobody has seen yet.
    pub generated: bool,
    /// It is the wallet that the node ran with before.
    pub migrated: bool,
    /// The public address, or `""` when it is not known.
    pub address: String,
}

/// The words of a wallet: who has them has its money. They are not printed by `Debug`, and go
/// nowhere but to the owner who asked for them.
#[derive(Clone, PartialEq, Eq)]
pub struct WalletWords(String);

impl WalletWords {
    pub fn new(words: String) -> Self {
        Self(words)
    }

    /// For the answer to the owner, and nothing else.
    pub fn reveal(self) -> String {
        self.0
    }
}

impl std::fmt::Debug for WalletWords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WalletWords(<redacted>)")
    }
}

/// Where a service keeps its wallet.
#[derive(Debug, Clone, Copy)]
pub struct WalletFile<'a> {
    /// The name of the service, for the texts.
    pub service: &'a str,
    /// The file in the container, and the key of the words in it.
    pub path: &'a str,
    pub key: &'a str,
}

/// Summary of one managed container or native unit (matches Go `runtime.ContainerInfo`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerInfo {
    pub slug: String,
    pub container_id: String,
    pub name: String,
    pub image: String,
    pub status: String,
    #[serde(default)]
    pub cpu_percent: f64,
    #[serde(default)]
    pub memory_mb: f64,
    #[serde(default = "default_instance")]
    pub instance: u32,
    #[serde(skip)]
    pub cpu_known: bool,
    #[serde(skip)]
    pub memory_known: bool,
    #[serde(skip)]
    pub net_rx_bytes: Option<u64>,
    #[serde(skip)]
    pub net_tx_bytes: Option<u64>,
    /// The proxy a proxied copy runs through; 0 for a direct copy.
    #[serde(skip)]
    pub proxy_id: i64,
    /// What a deploy did with the wallet that the service keeps in a file.
    #[serde(skip)]
    pub wallet: Option<WalletReport>,
}

fn default_instance() -> u32 {
    1
}

/// Host-to-container port binding.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortMapping {
    pub host_ip: String,
    pub host_port: u16,
    pub container_port: u16,
    pub protocol: String,
}

/// Container volume or bind mount specification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountSpec {
    pub source: String,
    pub target: String,
    pub read_only: bool,
    pub kind: String,
}

/// Full container deployment specification for B19b/B19c.
/// Custom `Debug` prints only the `env` keys, never their values (earner credentials).
#[derive(Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeploySpec {
    /// Match the restored node volume again on the session that creates and starts it.
    pub restored_volume: Option<String>,
    pub slug: String,
    pub image: String,
    pub env: BTreeMap<String, String>,
    pub instance: u32,
    pub create_only: bool,
    pub follow_tag: bool,
    pub expect_image: Option<String>,
    pub expected_container: Option<String>,
    pub settle_seconds: u32,
    pub ports: Vec<PortMapping>,
    pub mounts: Vec<MountSpec>,
    pub command: Vec<String>,
    pub network: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub devices: Vec<String>,
    pub gpus: Vec<String>,
    pub restart_policy: Option<String>,
    pub hostname: Option<String>,
    pub cap_add: Vec<String>,
    pub stop_timeout_secs: Option<u32>,
    pub user: Option<String>,
    /// The variables of `env` that go into a file in the container, so that Docker does not keep
    /// them. A deploy that cannot do that is refused.
    pub keys_in_file: Vec<String>,
}

impl fmt::Debug for DeploySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        f.debug_struct("DeploySpec")
            .field("slug", &self.slug)
            .field("image", &self.image)
            .field("env_keys", &env_keys)
            .field("instance", &self.instance)
            .field("create_only", &self.create_only)
            .field("follow_tag", &self.follow_tag)
            .field("expect_image", &self.expect_image)
            .field("expected_container", &self.expected_container)
            .field("settle_seconds", &self.settle_seconds)
            .field("ports", &self.ports)
            .field("mounts", &self.mounts)
            .field("command", &self.command)
            .field("network", &self.network)
            .field("labels", &self.labels)
            .field("devices", &self.devices)
            .field("gpus", &self.gpus)
            .field("restart_policy", &self.restart_policy)
            .field("hostname", &self.hostname)
            .field("cap_add", &self.cap_add)
            .field("stop_timeout_secs", &self.stop_timeout_secs)
            .field("user", &self.user)
            .field("keys_in_file", &self.keys_in_file)
            .finish()
    }
}

/// Detailed container inspection snapshot for drift detection (R41, S24).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerDetails {
    pub container_id: String,
    pub slug: String,
    pub name: String,
    pub image: String,
    pub image_digest: String,
    pub status: String,
    pub env_keys: Vec<String>,
    pub labels: BTreeMap<String, String>,
    pub networks: Vec<String>,
    pub mounts: Vec<MountSpec>,
    /// Its last start as the engine writes it, empty when it did not say.
    #[serde(default)]
    pub started_at: String,
}

/// One build of an image on this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalImage {
    /// The engine's own name for the build: the same one under every name that the image has.
    pub id: String,
    /// `repository@digest`, one for each repository that the build came from.
    pub repo_digests: Vec<String>,
    /// When it was made, as the engine writes it. Empty when it did not say.
    pub created: String,
}

/// Per-container live resource statistics for usage sampling (D02, D03).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerStats {
    pub slug: String,
    pub container_id: String,
    pub instance: u32,
    pub cpu_percent: f64,
    pub cpu_known: bool,
    pub memory_mb: f64,
    pub memory_known: bool,
    pub net_rx_bytes: Option<u64>,
    pub net_tx_bytes: Option<u64>,
}

/// Put the figures of `stats` into the copies of `infos`, by container ID. A copy without an entry,
/// or with a figure that was not read, keeps what it has: not known is never zero.
pub fn add_stats(infos: &mut [ContainerInfo], stats: &[ContainerStats]) {
    let by_id: std::collections::HashMap<&str, &ContainerStats> = stats
        .iter()
        .filter(|s| !s.container_id.is_empty())
        .map(|s| (s.container_id.as_str(), s))
        .collect();
    for info in infos.iter_mut() {
        let Some(s) = by_id.get(info.container_id.as_str()) else {
            continue;
        };
        if s.cpu_known {
            info.cpu_percent = s.cpu_percent;
            info.cpu_known = true;
        }
        if s.memory_known {
            info.memory_mb = s.memory_mb;
            info.memory_known = true;
        }
        if s.net_rx_bytes.is_some() || s.net_tx_bytes.is_some() {
            info.net_rx_bytes = s.net_rx_bytes;
            info.net_tx_bytes = s.net_tx_bytes;
        }
    }
}

/// Runtime lifecycle event (crash, respawn, start, stop) for D11.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerEvent {
    pub slug: String,
    pub container_id: String,
    pub action: String,
    pub detail: String,
    pub timestamp_secs: i64,
}

/// Options controlling container removal (mirrors Go `runtime.RemoveOptions`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemoveOptions {
    /// Also delete named Docker volumes mounted by the container. Host bind mounts are never deleted.
    pub delete_data: bool,
    /// Container paths whose contents cannot be recovered. `None` means no catalog entry was available,
    /// so every volume is treated as critical. `Some(empty)` means catalog declared none critical.
    pub critical: Option<BTreeMap<String, String>>,
    /// Separate explicit consent to delete volumes marked critical.
    pub allow_critical: bool,
    /// Stop grace period in seconds (`0` / `None` falls back to container default).
    pub stop_timeout_secs: Option<u32>,
    /// When set, remove only the container with this exact ID (rejecting stale plans).
    pub container_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContainerError {
    NotFound(String),
    Unavailable(String),
    Conflict(String),
    /// Another holder currently keeps the per-service lock (mirrors Go `slughold.ErrBusy`).
    Busy(String),
    /// Mutating operation called with a released or mismatched `HeldSlug` (mirrors Go `slughold.ErrNotHeld`).
    NotHeld(String),
    Cancelled,
    Timeout(String),
    Failed(String),
    /// The service may not run from this computer's own IP, so nothing was started.
    Refused(RouteError),
    /// A removed copy left one or more of its own named volumes on disk.
    VolumesLeft(Vec<String>),
}

impl fmt::Display for ContainerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(msg)
            | Self::Unavailable(msg)
            | Self::Conflict(msg)
            | Self::Busy(msg)
            | Self::NotHeld(msg)
            | Self::Timeout(msg)
            | Self::Failed(msg) => f.write_str(msg),
            Self::Cancelled => f.write_str(&say("go.runtime.lock.closing", &[])),
            Self::Refused(err) => err.fmt(f),
            Self::VolumesLeft(volumes) => f.write_str(&say(
                "go.runtime.deploy.volumesLeft",
                &[("names", &volumes.join("; "))],
            )),
        }
    }
}

impl std::error::Error for ContainerError {}

/// Proof token that its holder currently holds the per-service lock for `slug`
/// (mirrors Go `slughold.HeldSlug`, `internal/slughold/slughold.go`).
///
/// Only a [`SlugLocker`] (or `mint_for_test` under `test`/`fakes`) can construct a live
/// token. Releasing the paired [`SlugReleaseGuard`] invalidates the token so any
/// subsequent mutating call fails with [`ContainerError::NotHeld`].
///
/// External crates cannot forge a `HeldSlug` without taking a lock:
///
/// ```compile_fail
/// use std::sync::{Arc, atomic::AtomicBool};
/// use cashpilot_desktop_app::HeldSlug;
///
/// let _forged = HeldSlug::from_locker("pawns", Arc::new(AtomicBool::new(false)));
/// ```
///
/// ```compile_fail
/// use std::sync::{Arc, atomic::AtomicBool};
/// use cashpilot_desktop_app::HeldSlug;
///
/// let _forged = HeldSlug {
///     slug: "pawns".to_owned(),
///     released: Arc::new(AtomicBool::new(false)),
/// };
/// ```
#[derive(Debug, Clone)]
pub struct HeldSlug {
    slug: String,
    released: Arc<AtomicBool>,
}

impl HeldSlug {
    /// Mint an unlocked test proof for `slug` (mirrors Go `slughold.MintForTest`).
    #[cfg(any(test, feature = "fakes"))]
    pub fn mint_for_test(slug: impl Into<String>) -> Self {
        Self {
            slug: slug.into(),
            released: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The service slug whose lock this token proves.
    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// Verify this token is still held and matches `slug` (mirrors Go `slughold.Verify`).
    pub fn verify(&self, slug: &str) -> Result<(), ContainerError> {
        if self.released.load(Ordering::SeqCst) {
            return Err(ContainerError::NotHeld(format!(
                "held-slug lock for {:?} has already been released",
                self.slug
            )));
        }
        if self.slug != slug {
            return Err(ContainerError::NotHeld(format!(
                "held-slug lock is for {:?}, not {:?}",
                self.slug, slug
            )));
        }
        Ok(())
    }
}

/// RAII release guard paired with a [`HeldSlug`] from a [`SlugLocker`].
/// Dropping the guard marks the [`HeldSlug`] released and then frees the service.
#[must_use = "the service is free again as soon as this is dropped"]
pub struct SlugReleaseGuard {
    released: Arc<AtomicBool>,
    _held: Held,
}

impl Drop for SlugReleaseGuard {
    fn drop(&mut self) {
        self.released.store(true, Ordering::SeqCst);
    }
}

/// What frees the service when it is dropped.
enum Held {
    Folder(#[allow(dead_code, reason = "dropping it is its use")] ServiceLock),
    #[cfg(any(test, feature = "fakes"))]
    Memory(Arc<Mutex<BTreeSet<String>>>, String),
}

#[cfg(any(test, feature = "fakes"))]
impl Held {
    fn in_memory(all: &Arc<Mutex<BTreeSet<String>>>, slug: &str) -> Option<Self> {
        let free = all.lock().unwrap().insert(slug.to_owned());
        free.then(|| Self::Memory(Arc::clone(all), slug.to_owned()))
    }
}

#[cfg(any(test, feature = "fakes"))]
impl Drop for Held {
    fn drop(&mut self) {
        if let Self::Memory(all, slug) = self
            && let Ok(mut all) = all.lock()
        {
            all.remove(slug);
        }
    }
}

fn busy(slug: &str) -> ContainerError {
    ContainerError::Busy(say("go.runtime.lock.running", &[("name", slug)]))
}

fn not_locked(e: LockError) -> ContainerError {
    match e {
        LockError::Busy { slug } | LockError::TimeOver { slug } => busy(&slug),
        LockError::Cancelled { .. } => ContainerError::Cancelled,
        // Waiting does not cure this, so it is not "busy".
        LockError::Failed { slug, path, reason } => ContainerError::Failed(say(
            "go.runtime.lock.broken",
            &[
                ("name", &slug),
                ("path", &path.display().to_string()),
                ("error", &reason),
            ],
        )),
    }
}

/// The one lock of each service, issuing [`HeldSlug`] proof tokens. It holds against every other
/// part of this app and against every other process on the same data folder
/// ([`cashpilot_desktop_runtime::service_lock`]).
///
/// [`crate::DesktopApp`] makes it, and every part of the app takes it from there
/// ([`crate::DesktopApp::slug_locker`]). Until the app has its data folder, each service is
/// refused: a lock in memory alone would not keep the other process out.
#[derive(Clone)]
pub struct SlugLocker {
    locks: Locks,
}

#[derive(Clone)]
enum Locks {
    /// The folder is set once, by the start of the app.
    Folder(Arc<OnceLock<ServiceLocks>>),
    /// For tests with no folder. Only this process sees it.
    #[cfg(any(test, feature = "fakes"))]
    Memory(Arc<Mutex<BTreeSet<String>>>),
}

#[cfg(any(test, feature = "fakes"))]
impl Default for SlugLocker {
    fn default() -> Self {
        Self::new()
    }
}

impl SlugLocker {
    /// A locker in memory, for tests.
    #[cfg(any(test, feature = "fakes"))]
    pub fn new() -> Self {
        Self {
            locks: Locks::Memory(Arc::default()),
        }
    }

    /// The locker of the installation in `app_dir`, for tests with more than one process.
    #[cfg(any(test, feature = "fakes"))]
    pub fn in_folder(app_dir: &Path) -> Self {
        let locker = Self::unopened();
        locker.open(app_dir);
        locker
    }

    /// Refuses everything until [`Self::open`].
    pub(crate) fn unopened() -> Self {
        Self {
            locks: Locks::Folder(Arc::default()),
        }
    }

    /// From now on, for every clone, the locks are those of the installation in `app_dir`.
    pub(crate) fn open(&self, app_dir: &Path) {
        match &self.locks {
            Locks::Folder(folder) => {
                folder.get_or_init(|| ServiceLocks::new(app_dir));
            }
            #[cfg(any(test, feature = "fakes"))]
            Locks::Memory(_) => {}
        }
    }

    /// The locks of the folder, for what is locked besides a service. `None`: a test without one.
    pub fn folder(&self) -> Result<Option<&ServiceLocks>, ContainerError> {
        match &self.locks {
            Locks::Folder(folder) => opened(folder).map(Some),
            #[cfg(any(test, feature = "fakes"))]
            Locks::Memory(_) => Ok(None),
        }
    }

    /// Take the service only if nobody has it now, else [`ContainerError::Busy`].
    pub fn try_lock(
        &self,
        slug: impl Into<String>,
    ) -> Result<(HeldSlug, SlugReleaseGuard), ContainerError> {
        let slug = slug.into();
        let held = match &self.locks {
            Locks::Folder(folder) => {
                Held::Folder(opened(folder)?.try_lock(&slug).map_err(not_locked)?)
            }
            #[cfg(any(test, feature = "fakes"))]
            Locks::Memory(all) => Held::in_memory(all, &slug).ok_or_else(|| busy(&slug))?,
        };
        Ok(Self::proof(slug, held))
    }

    /// Take the service, waiting up to `limit` while somebody else has it, then
    /// [`ContainerError::Busy`]. The wait ends at once with `cancel`, as
    /// [`ContainerError::Cancelled`]. What was read before the wait decides nothing any more.
    pub async fn lock(
        &self,
        slug: &str,
        limit: Duration,
        cancel: &CancellationToken,
    ) -> Result<(HeldSlug, SlugReleaseGuard), ContainerError> {
        let held = match &self.locks {
            Locks::Folder(folder) => {
                let mut waiter = opened(folder)?.waiter(slug);
                let poll = || waiter.poll().map(|lock| lock.map(Held::Folder));
                wait_for_lock(poll, limit, cancel)
                    .await
                    .map_err(not_locked)?
            }
            #[cfg(any(test, feature = "fakes"))]
            Locks::Memory(all) => wait_for_lock(|| Ok(Held::in_memory(all, slug)), limit, cancel)
                .await
                .map_err(not_locked)?,
        };
        held.map(|held| Self::proof(slug.to_owned(), held))
            .ok_or_else(|| busy(slug))
    }

    fn proof(slug: String, held: Held) -> (HeldSlug, SlugReleaseGuard) {
        let released = Arc::new(AtomicBool::new(false));
        let token = HeldSlug {
            slug,
            released: Arc::clone(&released),
        };
        let guard = SlugReleaseGuard {
            released,
            _held: held,
        };
        (token, guard)
    }
}

fn opened(folder: &OnceLock<ServiceLocks>) -> Result<&ServiceLocks, ContainerError> {
    folder
        .get()
        .ok_or_else(|| ContainerError::Unavailable(say("go.runtime.lock.starting", &[])))
}

/// Ask `poll` again and again, never blocking the thread, until it has something, `limit` is
/// over (`None`) or `cancel` ends the wait. It is asked once in any case, and never after `limit`:
/// who waited has told the user by then that nothing was changed.
pub async fn wait_for_lock<T>(
    mut poll: impl FnMut() -> Result<Option<T>, LockError>,
    limit: Duration,
    cancel: &CancellationToken,
) -> Result<Option<T>, LockError> {
    let deadline = Instant::now() + limit;
    loop {
        if cancel.is_cancelled() {
            return Err(LockError::Cancelled {
                slug: String::new(),
            });
        }
        if let Some(got) = poll()? {
            return Ok(Some(got));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        tokio::select! {
            () = cancel.cancelled() => {}
            () = tokio::time::sleep(left.min(POLL_INTERVAL)) => {}
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
    }
}

/// Container runtime bound to a single checked engine session for removal operations
/// (mirrors Go `runtime.Bound` / `OpenEngine`, `internal/runtime/bound.go:10-54`).
///
/// Every step of a service's removal (primary container, copies, proxied copies) rides
/// the one connection the engine was checked on.
pub trait BoundContainerSession: Send + Sync {
    /// Opaque identifier of the checked engine session.
    fn session_id(&self) -> &str;

    /// What a removal would take, read on this session (Go `Bound.PlanRemoval`).
    fn plan_removal<'a>(
        &'a self,
        slug: &'a str,
        critical: Option<&'a BTreeMap<String, String>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>>;

    /// Which of `names` are volumes on this engine now, and how to reach it by hand (Go
    /// `fillRemovalReport`).
    fn removal_report<'a>(
        &'a self,
        names: &'a [String],
        cancel: CancellationToken,
    ) -> BoxFuture<'a, RemovalResult>;

    /// Remove the primary container on this checked session.
    fn remove<'a>(
        &'a self,
        held: &'a HeldSlug,
        plan: &'a RemovalPlan,
        instance: u32,
        opts: RemoveOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;

    /// The user removes copy `instance` of `slug`. Called before the removal, so that nothing
    /// starts it again: no undo of its last deploy, and not the guard of the LAN fence, which
    /// hears it through `note`. When that could not be noted, the removal is carried out all the
    /// same, and the answer is what the user has to know afterwards.
    fn not_wanted<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _slug: &'a str,
        _instance: u32,
        _note: StopNote<'a>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
        Box::pin(async { Ok(None) })
    }

    /// List copy indices of `slug` on this checked session (mirrors Go `Bound.Copies`).
    fn copies<'a>(
        &'a self,
        slug: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<u32>, ContainerError>>;

    /// Remove one numbered copy of `slug` on this checked session (mirrors Go `Bound.RemoveCopy`).
    /// `confirmed`: the plan that the user said yes to. When something is there that it does not
    /// name, that is an error and nothing of the copy is changed. `None`: nobody was asked, as for
    /// a deploy that wants fewer copies.
    #[allow(clippy::too_many_arguments)]
    fn remove_copy<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        copy_index: u32,
        stop_timeout_secs: u32,
        volumes: &'a [String],
        confirmed: Option<&'a RemovalPlan>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;

    /// Remove all proxied copies of `slug` on this checked session (mirrors Go `Bound.RemoveAllProxied`).
    /// `confirmed`: as in [`Self::remove_copy`].
    fn remove_all_proxied<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        confirmed: Option<&'a RemovalPlan>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Vec<String>, ContainerError>>;
}

/// What a managed container was created with, on settings that decide whether it works.
/// Names only, never values (env keys without values, mount targets without sources, no command).
/// Go `runtime.ContainerShape`, read for drift and loose-folder checks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerShape {
    pub id: String,
    pub slug: String,
    pub instance: u32,
    pub arch: String,
    pub image: String,
    pub cap_add: Vec<String>,
    pub cap_drop: Vec<String>,
    pub privileged: bool,
    pub network_mode: String,
    pub runtime: String,
    pub devices: Vec<String>,
    pub ports: Vec<String>,
    pub mounts: Vec<String>,
    pub env_keys: Vec<String>,
    pub entrypoint: Vec<String>,
    pub gpu: Vec<String>,
}

/// Why a service was not started from this computer's own IP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteError {
    /// Refused: `proxied_only`, `route_locked` or `in_secure_vm`. Not readable, so refused too:
    /// `setting_unknown`, `route_unknown` or `secure_vm_silent`.
    pub code: &'static str,
    pub message: String,
}

impl RouteError {
    /// The setting or the route could not be read, so nobody knows whether it may run.
    pub fn is_unknown(&self) -> bool {
        matches!(
            self.code,
            "setting_unknown" | "route_unknown" | "secure_vm_silent"
        )
    }
}

impl fmt::Display for RouteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RouteError {}

/// Whether a service may run from this computer's own IP. Every direct start asks this under
/// the service's lock, right before the start.
pub trait DirectStart: Send + Sync {
    /// Reads the setting and the route of `slug` anew at each call. An error when only proxies
    /// are allowed, when `slug` has a route, or when either cannot be read. Also when `slug` can run
    /// only in the Secure VM of this computer now. `leaving` is the
    /// proxy whose route the user agreed to leave: it allows that route only, and never a start
    /// that the setting refuses. An empty `slug` has no route that could be read, so it is an
    /// error too.
    fn direct_start_allowed(&self, slug: &str, leaving: Option<i64>) -> Result<(), RouteError>;
}

/// [`RouteError::code`] of a container that Docker does not have on the network it needs.
pub const NOT_ON_NETWORK: &str = "not_on_network";

/// The network that a container needs which runs only behind the LAN fence.
#[derive(Clone, Copy)]
pub struct FenceNetwork<'a> {
    /// The answer to this start. Its ID counts: two networks can have the same name.
    pub net: &'a FilteredNetwork,
    /// Who knows whether the filter holds it now.
    pub fence: &'a dyn LanFence,
}

impl<'a> FenceNetwork<'a> {
    pub fn id(&self) -> &'a str {
        self.net.id()
    }
}

/// What a runtime asks right before it starts a direct container.
#[derive(Clone, Copy)]
pub struct StartGate<'a> {
    pub direct: &'a dyn DirectStart,
    /// The proxy whose route the user agreed to leave with this deploy.
    pub leaving: Option<i64>,
    /// For a service that runs only behind the LAN fence: its containers start on this network
    /// and on no other, and only while the filter holds it.
    pub fence_network: Option<FenceNetwork<'a>>,
    /// For a start or restart: the ID of the container that the caller looked at. Another one
    /// that has its name by now is not started.
    pub container: Option<&'a str>,
}

impl StartGate<'_> {
    /// Ask for `slug` now. The answer holds for the start that follows at once, on the same
    /// connection: after any wait, ask again.
    pub fn check(&self, slug: &str) -> Result<(), ContainerError> {
        // This reads the store and a file, and can wait for them. So the filter, which is
        // known without a wait, comes last.
        self.direct
            .direct_start_allowed(slug, self.leaving)
            .map_err(ContainerError::Refused)?;
        if let Some(net) = self.fence_network
            && (net.id().is_empty() || !net.fence.still_filters(net.net))
        {
            return Err(ContainerError::Refused(RouteError {
                code: NOT_ON_NETWORK,
                message: say("go.runtime.fence.unknownNetwork", &[("name", slug)]),
            }));
        }
        Ok(())
    }

    /// The gate for the container a deploy replaces: the user agreed to a new container
    /// outside the route, not to the return of the old one.
    pub fn for_the_old_one(self) -> Self {
        Self {
            leaving: None,
            ..self
        }
    }
}

/// What [`ContainerRuntime::settle_direct`] needs to know about a service.
#[derive(Clone, Copy)]
pub struct DirectHold<'a> {
    pub direct: &'a dyn DirectStart,
    /// The service runs only behind the LAN fence, whose guard starts it again by itself.
    pub gated: bool,
    pub stop_timeout_secs: u32,
    /// Notes for that guard that a container was stopped on purpose, or that it was not
    /// (see [`crate::LanFence::mark_stopped`]).
    pub mark_stopped: &'a MarkStopped<'a>,
    pub step: HoldStep,
}

/// What a call of [`ContainerRuntime::settle_direct`] does where a service is refused. No service
/// waits with its restart policy for the stop of another one, which can take a minute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldStep {
    /// The restart policies, and what the guard has to know. Nothing is stopped.
    Policy,
    /// Look and decide again, and stop what is up.
    Stop,
}

/// Whether a container that runs only behind the fence is down because the user stopped it.
/// Only while Docker may still start it by itself does being down say so. One that failed to
/// start was not stopped. `up` is `None` when Docker did not say it: that counts as stopped,
/// because the guard then leaves it down.
pub fn stopped_by_user(up: Option<bool>, start_error: &str) -> bool {
    up.is_none_or(|up| !up && start_error.is_empty())
}

/// Who has to know that the user stops a container: the guard of the LAN fence starts one
/// that runs only behind the fence by itself.
#[derive(Clone, Copy)]
pub struct StopNote<'a> {
    /// The service runs only behind the fence. A container can also say so by its own label.
    pub gated: bool,
    /// See [`DirectHold::mark_stopped`]. It is told of every container, gated or not.
    pub mark_stopped: &'a MarkStopped<'a>,
    /// The ID of the container to stop. Without one it is the one that has the name.
    pub container: Option<&'a str>,
}

pub type MarkStopped<'a> = dyn Fn(&str, bool) -> Result<bool, String> + Send + Sync + 'a;

/// What [`ContainerRuntime::direct_slugs`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectServices {
    /// `true` for one with a container that [`ContainerRuntime::settle_direct`] left a note
    /// about: it changed the restart policy, or could not tell the guard of a stop.
    pub slugs: BTreeMap<String, bool>,
    /// The containers that nobody can settle, because the engine did not say enough about
    /// them, each with the reason.
    pub left: Vec<String>,
}

/// What [`ContainerRuntime::settle_direct`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectSettled {
    /// The copies it stopped, each with the reason.
    pub stopped: Vec<(u32, String)>,
    /// The containers that are not settled yet, each with the reason.
    pub left: Vec<String>,
    /// After [`HoldStep::Policy`]: one that is refused is up, or may be, so
    /// [`HoldStep::Stop`] has to follow.
    pub up: bool,
}

/// Async, cancellable engine trait for Docker / Podman / native earner providers.
pub trait ContainerRuntime: Send + Sync {
    /// Whether this is a stand-in that does nothing. See `crate::not_ready`.
    fn stand_in(&self) -> bool {
        false
    }

    /// The programs that start a service with its logins from a file. Without one, a
    /// [`DeploySpec::keys_in_file`] is refused.
    fn start_programs(&self) -> StartPrograms {
        StartPrograms::built()
    }

    /// What went wrong after a step that is done, such as a note that could not be removed. For
    /// the user, and only once: the next call has only what is new.
    fn take_warnings(&self) -> Vec<String> {
        Vec::new()
    }

    /// Whether the last deploy of the container `name` is not undone or finished, so that nobody
    /// knows what it left. Also when that cannot be read. `false` for a runtime without such notes.
    fn deploy_is_open<'a>(
        &'a self,
        _name: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    /// Go `shapeReader.ContainerShapes` (`internal/services/container_drift.go:20-60`):
    /// how every managed container was created. A runtime that cannot say returns an
    /// error, which is the default.
    fn container_shapes(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerShape>, ContainerError>> {
        Box::pin(async {
            Err(ContainerError::Unavailable(
                "this runtime cannot say how its containers were created".to_owned(),
            ))
        })
    }
    fn status(&self, cancel: CancellationToken) -> BoxFuture<'_, RuntimeStatus>;
    fn list(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerInfo>, ContainerError>>;
    fn deploy<'a>(
        &'a self,
        held: &'a HeldSlug,
        spec: &'a DeploySpec,
        gate: StartGate<'a>,
        progress: &'a (dyn Fn(&str) + Send + Sync),
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerInfo, ContainerError>>;
    /// The words in the wallet file of the first copy of `slug`, running or not (Go
    /// `SeedReader`). The caller has asked the owner first.
    fn read_wallet_words<'a>(
        &'a self,
        _slug: &'a str,
        file: WalletFile<'a>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<WalletWords, ContainerError>> {
        Box::pin(async move {
            Err(ContainerError::Unavailable(format!(
                "this runtime cannot read {}'s wallet file",
                file.service
            )))
        })
    }
    fn inspect<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerDetails, ContainerError>>;
    fn stats(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerStats>, ContainerError>>;
    fn pull<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, ContainerError>>;
    /// Get `image`, and an error when a deploy would not take it. For a caller that takes
    /// something down before the deploy.
    fn prepare_image<'a>(
        &'a self,
        spec: &'a DeploySpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async move { self.pull(&spec.image, cancel).await.map(drop) })
    }
    /// The build that `image`, a reference or an ID, names on this computer. `None`: none.
    fn local_image<'a>(
        &'a self,
        _image: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<LocalImage>, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }
    fn local_digest<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>>;
    fn remote_digest<'a>(
        &'a self,
        image: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>>;
    fn events(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerEvent>, ContainerError>>;
    fn create_network<'a>(
        &'a self,
        name: &'a str,
        labels: &'a BTreeMap<String, String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    /// Attach a container to the network with this ID. A stopped container then starts on
    /// that network or not at all.
    fn connect_network<'a>(
        &'a self,
        network_id: &'a str,
        container_id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    fn start<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        gate: StartGate<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    /// Stop a container for the user. That is noted with `note` first, and the note goes again
    /// when the container still runs. When it cannot be noted, the container is stopped all the
    /// same, and for one that runs only behind the LAN fence that is an error afterwards.
    fn stop<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        timeout_secs: u32,
        note: StopNote<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    fn restart<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        instance: u32,
        gate: StartGate<'a>,
        timeout_secs: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    /// Undo or finish the last deploy of the container `name` of `slug`, as its note says (see
    /// [`crate::OpenDeploy`]). Every way to recover comes here, and `held` proves that no deploy
    /// of the service is under way. `gated`: the catalog says that it runs only behind the LAN
    /// fence, so it is not started here. A runtime without such notes has nothing to do.
    fn recover_deploy<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _slug: &'a str,
        _name: &'a str,
        _gate: StartGate<'a>,
        _gated: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Recovery, ContainerError>> {
        Box::pin(async { Ok(Recovery::Nothing) })
    }
    /// The user starts or restarts copy `instance` of `slug`. Called first, before anybody looks
    /// at the container, because it can be another one afterwards: the last deploy is undone or
    /// finished, and one that is undone leaves the previous container, which then has to run.
    /// What became of that one, or `None` when no deploy was undone. After
    /// [`Back::Started`] nothing is left to do. An error: nothing may be
    /// started, and why. `gated` as in [`Self::recover_deploy`].
    fn settle_before_start<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _slug: &'a str,
        _instance: u32,
        _gate: StartGate<'a>,
        _gated: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<Back>, ContainerError>> {
        Box::pin(async { Ok(None) })
    }
    /// The services that have a direct container, stopped and set-aside ones included. Without
    /// `all` only those with a note are wanted, and when there is none the engine is not asked.
    fn direct_slugs(
        &self,
        all: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<DirectServices, ContainerError>>;
    /// Make the direct containers of `slug` fit what `hold.direct` says now. Refused: the
    /// engine does not start them by itself any more, and what is up is stopped, one of the two
    /// at a call (`hold.step`). Allowed: a
    /// restart policy that this changed before is `unless-stopped` again, and nothing is
    /// started. Not known: nothing is changed.
    fn settle_direct<'a>(
        &'a self,
        held: &'a HeldSlug,
        slug: &'a str,
        hold: DirectHold<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<DirectSettled, ContainerError>>;
    fn remove<'a>(
        &'a self,
        held: &'a HeldSlug,
        plan: &'a RemovalPlan,
        instance: u32,
        opts: RemoveOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    fn plan_removal<'a>(
        &'a self,
        slug: &'a str,
        critical: Option<&'a BTreeMap<String, String>>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>>;
    fn logs<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        lines: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, ContainerError>>;
    /// Open one checked engine session for bound removal steps (mirrors Go `OpenEngine` + `On`).
    fn open_session(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Box<dyn BoundContainerSession>, ContainerError>>;
}

/// The `reason` of a runtime that is a stand-in. Nobody looked at Docker, so this
/// status is no news about it: no alert is made from it.
pub const STAND_IN_REASON: &str = "not_implemented";

/// Honest production stub wired in the GUI until B19b supplies the real Docker engine.
/// Always reports `available: false` and `reason: "not_implemented"`.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableContainerRuntime;

impl ContainerRuntime for UnavailableContainerRuntime {
    fn stand_in(&self) -> bool {
        true
    }

    fn status(&self, _cancel: CancellationToken) -> BoxFuture<'_, RuntimeStatus> {
        Box::pin(async {
            RuntimeStatus {
                available: false,
                native_available: false,
                reason: STAND_IN_REASON.to_owned(),
                message: "Container runtime is not available in this build.".to_owned(),
                ..RuntimeStatus::default()
            }
        })
    }

    fn list(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerInfo>, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn deploy<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _spec: &'a DeploySpec,
        _gate: StartGate<'a>,
        _progress: &'a (dyn Fn(&str) + Send + Sync),
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerInfo, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn inspect<'a>(
        &'a self,
        _slug: &'a str,
        _instance: u32,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerDetails, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn stats(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerStats>, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn pull<'a>(
        &'a self,
        _image: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn local_digest<'a>(
        &'a self,
        _image: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn remote_digest<'a>(
        &'a self,
        _image: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn events(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerEvent>, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn direct_slugs(
        &self,
        _all: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<DirectServices, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn settle_direct<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _slug: &'a str,
        _hold: DirectHold<'a>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<DirectSettled, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn create_network<'a>(
        &'a self,
        _name: &'a str,
        _labels: &'a BTreeMap<String, String>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn connect_network<'a>(
        &'a self,
        _network: &'a str,
        _container_id: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn start<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _slug: &'a str,
        _instance: u32,
        _gate: StartGate<'a>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn stop<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _slug: &'a str,
        _instance: u32,
        _timeout_secs: u32,
        _note: StopNote<'a>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn restart<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _slug: &'a str,
        _instance: u32,
        _gate: StartGate<'a>,
        _timeout_secs: u32,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn remove<'a>(
        &'a self,
        _held: &'a HeldSlug,
        _plan: &'a RemovalPlan,
        _instance: u32,
        _opts: RemoveOptions,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn plan_removal<'a>(
        &'a self,
        _slug: &'a str,
        _critical: Option<&'a BTreeMap<String, String>>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn logs<'a>(
        &'a self,
        _slug: &'a str,
        _instance: u32,
        _lines: usize,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<String, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn open_session(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Box<dyn BoundContainerSession>, ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;

    #[derive(Default)]
    struct FakeContainerState {
        status: RuntimeStatus,
        containers: BTreeMap<(String, u32), ContainerInfo>,
        details: BTreeMap<(String, u32), ContainerDetails>,
        digests: BTreeMap<String, (Option<String>, Option<String>)>,
        /// What is said about a build, by its ID. One that is not here has its ID only.
        builds: BTreeMap<String, Result<Option<LocalImage>, ContainerError>>,
        networks: BTreeMap<String, Vec<String>>,
        events: Vec<ContainerEvent>,
        logs: BTreeMap<(String, u32), Vec<String>>,
        proxied_copies: BTreeMap<String, Vec<String>>,
        /// See [`FakeContainerRuntime::meddle_before`].
        meddle: Option<(&'static str, String, u32)>,
        next_id: u64,
        next_session: u64,
        fail_with: Option<ContainerError>,
        calls: Vec<String>,
        /// `None`: the shapes cannot be read.
        shapes: Option<Vec<ContainerShape>>,
        before_gate: Option<BeforeGate>,
        recover: Option<Recover>,
        before_start: Option<BeforeStart>,
        during_logs: Option<Arc<dyn Fn() + Send + Sync>>,
        /// `fence_network` of each gate so far.
        fence_networks: Vec<Option<String>>,
        off_network: usize,
        /// Containers whose restart policy a pass set to `no`.
        held_policies: BTreeSet<(String, u32)>,
        /// Containers that a pass cannot settle.
        unsettled: BTreeSet<String>,
        undescribed: Vec<String>,
        stop_wants: Vec<Option<String>>,
        fail_stops: bool,
        /// The step of a removal or a deploy that fails.
        fail_step: &'static str,
        critical: bool,
        fail_proxied: bool,
        fail_not_wanted: bool,
        warnings: Vec<String>,
        wallet: Option<WalletReport>,
        words: Option<WalletWords>,
        create_error: Option<String>,
        open: bool,
        start_programs: StartPrograms,
        specs: Vec<DeploySpec>,
    }

    type BeforeGate = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;
    type Recover = Arc<
        dyn Fn(String, bool) -> BoxFuture<'static, Result<Recovery, ContainerError>> + Send + Sync,
    >;

    type BeforeStart = Arc<dyn Fn() -> Result<Option<Back>, ContainerError> + Send + Sync>;

    struct Allowed;

    impl DirectStart for Allowed {
        fn direct_start_allowed(&self, _: &str, _: Option<i64>) -> Result<(), RouteError> {
            Ok(())
        }
    }

    /// A gate for tests that allows every start.
    pub fn open_gate() -> StartGate<'static> {
        StartGate {
            direct: &Allowed,
            leaving: None,
            fence_network: None,
            container: None,
        }
    }

    /// A [`DirectStart`] for tests: allows every start until it is given a refusal.
    #[derive(Default)]
    pub struct FakeDirectStart {
        refusal: Mutex<Option<RouteError>>,
        asked: Mutex<Vec<(String, Option<i64>)>>,
    }

    impl FakeDirectStart {
        pub fn refuse(&self, code: &'static str) {
            *self.refusal.lock().unwrap() = Some(RouteError {
                code,
                message: format!("not from this IP: {code}"),
            });
        }

        pub fn allow(&self) {
            *self.refusal.lock().unwrap() = None;
        }

        /// Each question so far: the service, and the route the user agreed to leave.
        pub fn asked(&self) -> Vec<(String, Option<i64>)> {
            self.asked.lock().unwrap().clone()
        }

        pub fn gate(&self) -> StartGate<'_> {
            StartGate {
                direct: self,
                leaving: None,
                fence_network: None,
                container: None,
            }
        }
    }

    impl DirectStart for FakeDirectStart {
        fn direct_start_allowed(&self, slug: &str, leaving: Option<i64>) -> Result<(), RouteError> {
            self.asked.lock().unwrap().push((slug.to_owned(), leaving));
            self.refusal.lock().unwrap().clone().map_or(Ok(()), Err)
        }
    }

    /// In-memory fake implementation of [`ContainerRuntime`] for tests and Wave 1 crates.
    pub struct FakeContainerRuntime {
        inner: Arc<Mutex<FakeContainerState>>,
    }

    impl Default for FakeContainerRuntime {
        fn default() -> Self {
            Self::new(RuntimeStatus {
                available: true,
                kind: "docker".to_owned(),
                reason: "ready".to_owned(),
                message: "Fake container runtime ready".to_owned(),
                version: "27.0.0-fake".to_owned(),
                ..RuntimeStatus::default()
            })
        }
    }

    impl FakeContainerState {
        /// The answer to a call that may fail ([`FakeContainerRuntime::set_fail_step`]).
        fn fails(&mut self, step: &str) -> Result<(), ContainerError> {
            if let Some((_, slug, instance)) = self.meddle.take_if(|(at, ..)| *at == step) {
                self.meddle_with(&slug, instance);
            }
            if self.fail_step == step {
                return Err(ContainerError::Failed(format!("{step} failed")));
            }
            Ok(())
        }

        fn meddle_with(&mut self, slug: &str, instance: u32) {
            let id = "of-another-client".to_owned();
            if instance == 0 {
                self.proxied_copies
                    .entry(slug.to_owned())
                    .or_default()
                    .push(id);
                return;
            }
            let (own, key) = ((slug.to_owned(), 1), (slug.to_owned(), instance));
            let mut info = self.containers[&own].clone();
            let mut details = self.details[&own].clone();
            (info.instance, info.container_id) = (instance, id.clone());
            details.container_id = id;
            self.containers.insert(key.clone(), info);
            self.details.insert(key, details);
        }
    }

    impl FakeContainerRuntime {
        pub fn new(status: RuntimeStatus) -> Self {
            Self {
                inner: Arc::new(Mutex::new(FakeContainerState {
                    status,
                    ..FakeContainerState::default()
                })),
            }
        }

        pub fn set_status(&self, status: RuntimeStatus) {
            self.inner.lock().unwrap().status = status;
        }

        pub fn set_failure(&self, err: Option<ContainerError>) {
            self.inner.lock().unwrap().fail_with = err;
        }

        /// The start programs that this build has. It has none until then.
        pub fn set_start_programs(&self, programs: StartPrograms) {
            self.inner.lock().unwrap().start_programs = programs;
        }

        /// What was deployed so far.
        pub fn specs(&self) -> Vec<DeploySpec> {
            self.inner.lock().unwrap().specs.clone()
        }

        /// What `container_shapes` answers; `None` makes it fail.
        pub fn set_shapes(&self, shapes: Option<Vec<ContainerShape>>) {
            self.inner.lock().unwrap().shapes = shapes;
        }

        /// What happens in a deploy, start or restart before its gate is asked, as during a
        /// pull. It gets the call as [`Self::calls`] will show it.
        pub fn set_before_gate(
            &self,
            f: impl Fn(String) -> BoxFuture<'static, ()> + Send + Sync + 'static,
        ) {
            self.inner.lock().unwrap().before_gate = Some(Arc::new(f));
        }

        async fn pass_gate(
            &self,
            gate: StartGate<'_>,
            slug: &str,
            inst: u32,
            call: String,
        ) -> Result<(), ContainerError> {
            let before = self.inner.lock().unwrap().before_gate.clone();
            if let Some(before) = before {
                before(call).await;
            }
            {
                let mut st = self.inner.lock().unwrap();
                st.fence_networks
                    .push(gate.fence_network.map(|net| net.id().to_owned()));
                let now = st.details.get(&(slug.to_owned(), inst));
                if let (Some(want), Some(now)) = (gate.container, now)
                    && now.container_id != want
                {
                    return Err(ContainerError::NotFound(crate::i18n::say(
                        "go.runtime.recover.replaced",
                        &[("name", &now.name)],
                    )));
                }
                if st.off_network > 0 {
                    st.off_network -= 1;
                    return Err(ContainerError::Refused(RouteError {
                        code: NOT_ON_NETWORK,
                        message: "not on the filtered network".to_owned(),
                    }));
                }
            }
            gate.check(slug)
        }

        /// The containers a pass set to restart policy `no` and did not give back yet.
        pub fn held_policies(&self) -> Vec<(String, u32)> {
            let st = self.inner.lock().unwrap();
            st.held_policies.iter().cloned().collect()
        }

        /// Every stop fails, and the container runs on.
        pub fn set_fail_stops(&self, fail: bool) {
            self.inner.lock().unwrap().fail_stops = fail;
        }

        /// This step of every removal or deploy fails, by the name of its call. Empty: none.
        pub fn set_fail_step(&self, step: &'static str) {
            self.inner.lock().unwrap().fail_step = step;
        }

        /// Right before this step, once, another Docker client puts a container of its own in the
        /// place of this copy, or beside the others when there is none. 0: one behind a proxy.
        pub fn meddle_before(&self, step: &'static str, slug: &str, instance: u32) {
            self.inner.lock().unwrap().meddle = Some((step, slug.to_owned(), instance));
        }

        /// Every removal finds a volume that must not be deleted without a second question.
        pub fn set_critical(&self, critical: bool) {
            self.inner.lock().unwrap().critical = critical;
        }

        /// The copies behind a proxy cannot be removed.
        pub fn set_fail_proxied(&self, fail: bool) {
            self.inner.lock().unwrap().fail_proxied = fail;
        }

        /// Nothing can note that the user does not want a container.
        pub fn set_fail_not_wanted(&self, fail: bool) {
            self.inner.lock().unwrap().fail_not_wanted = fail;
        }

        /// The engine refuses to change the restart policy of these services.
        /// `container` of each [`StopNote`] so far.
        pub fn stop_wants(&self) -> Vec<Option<String>> {
            self.inner.lock().unwrap().stop_wants.clone()
        }

        /// What [`ContainerRuntime::direct_slugs`] names as not described.
        pub fn set_undescribed(&self, left: &[&str]) {
            self.inner.lock().unwrap().undescribed = left.iter().map(|s| (*s).to_owned()).collect();
        }

        pub fn set_unsettled(&self, slugs: &[&str]) {
            self.inner.lock().unwrap().unsettled = slugs.iter().map(|s| (*s).to_owned()).collect();
        }

        /// The filtered network each deploy, start and restart so far was given.
        pub fn fence_networks(&self) -> Vec<Option<String>> {
            self.inner.lock().unwrap().fence_networks.clone()
        }

        /// Somebody else removed this container.
        pub fn vanish(&self, slug: &str, instance: u32) {
            let mut st = self.inner.lock().unwrap();
            let key = (slug.to_owned(), instance);
            st.containers.remove(&key);
            st.details.remove(&key);
        }

        /// What copy `instance` of `slug` uses from now on.
        pub fn set_usage(&self, slug: &str, instance: u32, cpu: Option<f64>, memory: Option<f64>) {
            let mut st = self.inner.lock().unwrap();
            let c = st.containers.get_mut(&(slug.to_owned(), instance));
            let c = c.expect("no such container");
            (c.cpu_known, c.memory_known) = (cpu.is_some(), memory.is_some());
            c.cpu_percent = cpu.unwrap_or_default();
            c.memory_mb = memory.unwrap_or_default();
        }

        /// Something outside the app changes this container.
        pub fn change_details(
            &self,
            slug: &str,
            instance: u32,
            change: impl FnOnce(&mut ContainerDetails),
        ) {
            let mut st = self.inner.lock().unwrap();
            change(st.details.get_mut(&(slug.to_owned(), instance)).unwrap());
        }

        /// What [`ContainerRuntime::recover_deploy`] answers for a container name, and whether the
        /// catalog says that it is gated. Without it there is nothing to recover.
        pub fn set_recover(
            &self,
            f: impl Fn(String, bool) -> BoxFuture<'static, Result<Recovery, ContainerError>>
            + Send
            + Sync
            + 'static,
        ) {
            self.inner.lock().unwrap().recover = Some(Arc::new(f));
        }

        /// What [`ContainerRuntime::settle_before_start`] does and answers. Without it, no
        /// deploy was undone.
        pub fn set_before_start(
            &self,
            f: impl Fn() -> Result<Option<Back>, ContainerError> + Send + Sync + 'static,
        ) {
            self.inner.lock().unwrap().before_start = Some(Arc::new(f));
        }

        /// What happens while [`ContainerRuntime::logs`] reads.
        pub fn set_during_logs(&self, f: impl Fn() + Send + Sync + 'static) {
            self.inner.lock().unwrap().during_logs = Some(Arc::new(f));
        }

        /// What the next [`ContainerRuntime::take_warnings`] says.
        pub fn warn(&self, warning: &str) {
            self.inner.lock().unwrap().warnings.push(warning.to_owned());
        }

        /// The next `n` deploys, starts and restarts find their container on another network.
        pub fn set_off_network(&self, n: usize) {
            self.inner.lock().unwrap().off_network = n;
        }

        pub fn set_digests(&self, image: &str, local: Option<String>, remote: Option<String>) {
            self.inner
                .lock()
                .unwrap()
                .digests
                .insert(image.to_owned(), (local, remote));
        }

        /// What [`ContainerRuntime::local_image`] says about the build `id`.
        pub fn set_build(&self, id: &str, says: Result<Option<LocalImage>, ContainerError>) {
            let mut st = self.inner.lock().unwrap();
            st.builds.insert(id.to_owned(), says);
        }

        /// The first copy of `slug` runs the build `id`.
        pub fn set_running_build(&self, slug: &str, id: &str) {
            let mut st = self.inner.lock().unwrap();
            let key = (slug.to_owned(), 1);
            st.details.get_mut(&key).unwrap().image_digest = id.to_owned();
        }

        pub fn push_event(&self, ev: ContainerEvent) {
            self.inner.lock().unwrap().events.push(ev);
        }

        pub fn push_log(&self, slug: &str, instance: u32, line: impl Into<String>) {
            let key = (slug.to_owned(), normalize_instance(instance));
            self.inner
                .lock()
                .unwrap()
                .logs
                .entry(key)
                .or_default()
                .push(line.into());
        }

        pub fn calls(&self) -> Vec<String> {
            self.inner.lock().unwrap().calls.clone()
        }
    }

    fn normalize_instance(instance: u32) -> u32 {
        if instance == 0 { 1 } else { instance }
    }

    fn container_name(slug: &str, instance: u32) -> String {
        let inst = normalize_instance(instance);
        if inst <= 1 {
            format!("cashpilot-{slug}")
        } else {
            format!("cashpilot-{slug}-{inst}")
        }
    }

    fn check_cancel(cancel: &CancellationToken) -> Result<(), ContainerError> {
        if cancel.is_cancelled() {
            Err(ContainerError::Cancelled)
        } else {
            Ok(())
        }
    }

    impl FakeContainerRuntime {
        /// What each deploy of a first copy says about the wallet from now on.
        pub fn set_wallet(&self, report: WalletReport) {
            self.inner.lock().unwrap().wallet = Some(report);
        }

        /// What [`ContainerRuntime::read_wallet_words`] reads.
        pub fn set_wallet_words(&self, words: String) {
            self.inner.lock().unwrap().words = Some(WalletWords::new(words));
        }

        /// The last deploy is not undone.
        pub fn leave_deploy_open(&self) {
            self.inner.lock().unwrap().open = true;
        }

        /// Docker refuses each deploy with this text.
        pub fn refuse_deploys(&self, why: &str) {
            self.inner.lock().unwrap().create_error = Some(why.to_owned());
        }
    }

    impl ContainerRuntime for FakeContainerRuntime {
        fn start_programs(&self) -> StartPrograms {
            self.inner.lock().unwrap().start_programs
        }

        fn deploy_is_open<'a>(
            &'a self,
            _name: &'a str,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, bool> {
            let open = self.inner.lock().unwrap().open;
            Box::pin(async move { open })
        }

        fn read_wallet_words<'a>(
            &'a self,
            slug: &'a str,
            _file: WalletFile<'a>,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<WalletWords, ContainerError>> {
            let words = self.inner.lock().unwrap().words.clone();
            Box::pin(async move { words.ok_or_else(|| ContainerError::NotFound(slug.to_owned())) })
        }

        fn settle_before_start<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            _instance: u32,
            _gate: StartGate<'a>,
            _gated: bool,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Option<Back>, ContainerError>> {
            Box::pin(async move {
                held.verify(slug)?;
                let settle = self.inner.lock().unwrap().before_start.clone();
                settle.map_or(Ok(None), |settle| settle())
            })
        }
        fn recover_deploy<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            name: &'a str,
            _gate: StartGate<'a>,
            gated: bool,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Recovery, ContainerError>> {
            Box::pin(async move {
                held.verify(slug)?;
                let recover = {
                    let mut st = self.inner.lock().unwrap();
                    st.calls.push(format!("recover_deploy:{name}"));
                    st.recover.clone()
                };
                match recover {
                    Some(recover) => recover(name.to_owned(), gated).await,
                    None => Ok(Recovery::Nothing),
                }
            })
        }

        fn take_warnings(&self) -> Vec<String> {
            std::mem::take(&mut self.inner.lock().unwrap().warnings)
        }

        fn container_shapes(
            &self,
            _cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ContainerShape>, ContainerError>> {
            let shapes = self.inner.lock().unwrap().shapes.clone();
            Box::pin(async move {
                shapes.ok_or_else(|| ContainerError::Unavailable("shapes not readable".to_owned()))
            })
        }

        fn status(&self, _cancel: CancellationToken) -> BoxFuture<'_, RuntimeStatus> {
            let status = self.inner.lock().unwrap().status.clone();
            Box::pin(async move { status })
        }

        fn list(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ContainerInfo>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push("list".to_owned());
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(st.containers.values().cloned().collect())
            })
        }

        fn deploy<'a>(
            &'a self,
            held: &'a HeldSlug,
            spec: &'a DeploySpec,
            gate: StartGate<'a>,
            progress: &'a (dyn Fn(&str) + Send + Sync),
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ContainerInfo, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(&spec.slug)?;
                progress("starting");
                let inst = normalize_instance(spec.instance);
                let call = format!("deploy:{}:{inst}", spec.slug);
                self.pass_gate(
                    gate,
                    &spec.slug,
                    normalize_instance(spec.instance),
                    call.clone(),
                )
                .await?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push(call);
                st.fails("deploy")?;
                if let Some(why) = st.create_error.clone() {
                    return Err(ContainerError::Failed(why));
                }
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let key = (spec.slug.clone(), inst);
                if spec.create_only && st.containers.contains_key(&key) {
                    return Err(ContainerError::Conflict(format!(
                        "container {} already exists",
                        container_name(&spec.slug, inst)
                    )));
                }
                if let Some(ref expected) = spec.expected_container {
                    let current = st.containers.get(&key).map(|c| c.container_id.as_str());
                    if current != Some(expected.as_str()) {
                        return Err(ContainerError::Conflict(format!(
                            "expected container {expected}, found {current:?}"
                        )));
                    }
                }
                st.next_id += 1;
                let cid = format!("fake-{:012x}", st.next_id);
                let name = container_name(&spec.slug, inst);
                let status = if spec.create_only {
                    "created".to_owned()
                } else {
                    "running".to_owned()
                };
                let info = ContainerInfo {
                    slug: spec.slug.clone(),
                    container_id: cid.clone(),
                    name: name.clone(),
                    image: spec.image.clone(),
                    status: status.clone(),
                    instance: inst,
                    wallet: st.wallet.clone().filter(|_| inst == 1),
                    ..ContainerInfo::default()
                };
                // A digest stands for the ID of the build here.
                let build = st.digests.get(&spec.image).cloned();
                let build = build.and_then(|(local, remote)| remote.or(local));
                let build = build.unwrap_or_else(|| "sha256:fake".to_owned());
                let details = ContainerDetails {
                    container_id: cid,
                    slug: spec.slug.clone(),
                    name,
                    image: spec.image.clone(),
                    image_digest: build,
                    status,
                    env_keys: spec.env.keys().cloned().collect(),
                    labels: spec.labels.clone(),
                    networks: spec.network.clone().into_iter().collect(),
                    mounts: spec.mounts.clone(),
                    started_at: "at the deploy".to_owned(),
                };
                st.specs.push(spec.clone());
                st.containers.insert(key.clone(), info.clone());
                st.details.insert(key, details);
                drop(st);
                progress("ready");
                Ok(info)
            })
        }

        fn inspect<'a>(
            &'a self,
            slug: &'a str,
            instance: u32,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ContainerDetails, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(instance);
                st.calls.push(format!("inspect:{slug}:{inst}"));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.details
                    .get(&(slug.to_owned(), inst))
                    .cloned()
                    .ok_or_else(|| ContainerError::NotFound(container_name(slug, inst)))
            })
        }

        fn stats(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ContainerStats>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push("stats".to_owned());
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(st
                    .containers
                    .values()
                    .map(|c| ContainerStats {
                        slug: c.slug.clone(),
                        container_id: c.container_id.clone(),
                        instance: c.instance,
                        cpu_percent: c.cpu_percent,
                        cpu_known: c.cpu_known,
                        memory_mb: c.memory_mb,
                        memory_known: c.memory_known,
                        net_rx_bytes: c.net_rx_bytes,
                        net_tx_bytes: c.net_tx_bytes,
                    })
                    .collect())
            })
        }

        fn pull<'a>(
            &'a self,
            image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!("pull:{image}"));
                st.fails("pull")?;
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let digest = st
                    .digests
                    .get(image)
                    .and_then(|(_, r)| r.clone())
                    .unwrap_or_else(|| "sha256:fake".to_owned());
                st.digests
                    .entry(image.to_owned())
                    .and_modify(|(l, _)| *l = Some(digest.clone()))
                    .or_insert((Some(digest.clone()), Some(digest.clone())));
                Ok(digest)
            })
        }

        fn local_image<'a>(
            &'a self,
            image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Option<LocalImage>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let st = self.inner.lock().unwrap();
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let named = st.digests.get(image).and_then(|(l, _)| l.clone());
                let is_id = image.starts_with("sha256:");
                let Some(id) = named.or_else(|| is_id.then(|| image.to_owned())) else {
                    return Ok(None);
                };
                st.builds.get(&id).cloned().unwrap_or_else(|| {
                    Ok(Some(LocalImage {
                        id,
                        ..LocalImage::default()
                    }))
                })
            })
        }

        fn local_digest<'a>(
            &'a self,
            image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let st = self.inner.lock().unwrap();
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(st.digests.get(image).and_then(|(l, _)| l.clone()))
            })
        }

        fn remote_digest<'a>(
            &'a self,
            image: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let st = self.inner.lock().unwrap();
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(st.digests.get(image).and_then(|(_, r)| r.clone()))
            })
        }

        fn events(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Vec<ContainerEvent>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let st = self.inner.lock().unwrap();
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(st.events.clone())
            })
        }

        fn direct_slugs(
            &self,
            all: bool,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<DirectServices, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                if !all && st.held_policies.is_empty() {
                    return Ok(DirectServices::default());
                }
                st.calls.push("direct_slugs".to_owned());
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let mut out = DirectServices {
                    left: st.undescribed.clone(),
                    ..DirectServices::default()
                };
                for key in st.containers.keys() {
                    *out.slugs.entry(key.0.clone()).or_default() |= st.held_policies.contains(key);
                }
                Ok(out)
            })
        }

        fn settle_direct<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            hold: DirectHold<'a>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<DirectSettled, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(slug)?;
                let stop = hold.step == HoldStep::Stop;
                let call = if stop {
                    format!("stop_direct:{slug}")
                } else {
                    format!("settle_direct:{slug}")
                };
                let before = self.inner.lock().unwrap().before_gate.clone();
                if let Some(before) = before {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(ContainerError::Cancelled),
                        () = before(call.clone()) => {}
                    }
                }
                let allowed = hold.direct.direct_start_allowed(slug, None);
                let mut st = self.inner.lock().unwrap();
                st.calls.push(call);
                let mut done = DirectSettled::default();
                let keys: Vec<_> = st
                    .containers
                    .keys()
                    .filter(|k| k.0 == slug)
                    .cloned()
                    .collect();
                for key in keys {
                    let name = container_name(slug, key.1);
                    match &allowed {
                        _ if st.unsettled.contains(slug) => {
                            done.left.push(format!("{name} (update refused)"));
                        }
                        Err(e) if e.is_unknown() => done.left.push(format!("{name} ({e})")),
                        Ok(()) => {
                            st.held_policies.remove(&key);
                        }
                        Err(why) => {
                            if !stop {
                                st.held_policies.insert(key.clone());
                            }
                            let Some(c) = st.containers.get_mut(&key) else {
                                continue;
                            };
                            if c.status == "running" && !stop {
                                done.up = true;
                            } else if c.status == "running" {
                                if hold.gated {
                                    (hold.mark_stopped)(&name, true)
                                        .map_err(ContainerError::Failed)?;
                                }
                                c.status = "exited".to_owned();
                                done.stopped.push((key.1, why.to_string()));
                                if let Some(d) = st.details.get_mut(&key) {
                                    d.status = "exited".to_owned();
                                }
                            }
                        }
                    }
                }
                Ok(done)
            })
        }

        fn create_network<'a>(
            &'a self,
            name: &'a str,
            _labels: &'a BTreeMap<String, String>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!("create_network:{name}"));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.networks.entry(name.to_owned()).or_default();
                Ok(())
            })
        }

        fn connect_network<'a>(
            &'a self,
            network: &'a str,
            container_id: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                st.calls
                    .push(format!("connect_network:{network}:{container_id}"));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.networks
                    .entry(network.to_owned())
                    .or_default()
                    .push(container_id.to_owned());
                // Inspection reads `details`, so the attachment shows there too.
                for det in st.details.values_mut() {
                    if det.container_id == container_id
                        && !det.networks.iter().any(|n| n == network)
                    {
                        det.networks.push(network.to_owned());
                    }
                }
                Ok(())
            })
        }

        fn start<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            instance: u32,
            gate: StartGate<'a>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(slug)?;
                let inst = normalize_instance(instance);
                let call = format!("start:{slug}:{inst}");
                self.pass_gate(gate, slug, inst, call.clone()).await?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push(call);
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let key = (slug.to_owned(), inst);
                let c = st
                    .containers
                    .get_mut(&key)
                    .ok_or_else(|| ContainerError::NotFound(container_name(slug, inst)))?;
                c.status = "running".to_owned();
                if let Some(d) = st.details.get_mut(&key) {
                    d.status = "running".to_owned();
                }
                Ok(())
            })
        }

        fn stop<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            instance: u32,
            _timeout_secs: u32,
            note: StopNote<'a>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(slug)?;
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(instance);
                let name = container_name(slug, inst);
                let details = st.details.get(&(slug.to_owned(), inst));
                let labelled = details.is_some_and(|d| {
                    d.labels.get("cashpilot.fence-gated").map(String::as_str) == Some("true")
                });
                let noted = (note.mark_stopped)(&name, true);
                let gated = note.gated || labelled;
                st.calls.push(format!("stop:{slug}:{inst}"));
                st.stop_wants.push(note.container.map(str::to_owned));
                if st.fail_stops {
                    if noted.unwrap_or(true) {
                        let _ = (note.mark_stopped)(&name, false);
                    }
                    return Err(ContainerError::Failed("stop refused".to_owned()));
                }
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let key = (slug.to_owned(), inst);
                let c = st
                    .containers
                    .get_mut(&key)
                    .ok_or_else(|| ContainerError::NotFound(container_name(slug, inst)))?;
                c.status = "exited".to_owned();
                if let Some(d) = st.details.get_mut(&key) {
                    d.status = "exited".to_owned();
                }
                match noted {
                    Err(e) if gated => Err(ContainerError::Failed(format!(
                        "{name} is stopped, but that could not be noted: {e}"
                    ))),
                    _ => Ok(()),
                }
            })
        }

        fn restart<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            instance: u32,
            gate: StartGate<'a>,
            _timeout_secs: u32,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(slug)?;
                let inst = normalize_instance(instance);
                let call = format!("restart:{slug}:{inst}");
                self.pass_gate(gate, slug, inst, call.clone()).await?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push(call);
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let key = (slug.to_owned(), inst);
                let c = st
                    .containers
                    .get_mut(&key)
                    .ok_or_else(|| ContainerError::NotFound(container_name(slug, inst)))?;
                c.status = "running".to_owned();
                if let Some(d) = st.details.get_mut(&key) {
                    d.status = "running".to_owned();
                }
                Ok(())
            })
        }

        fn remove<'a>(
            &'a self,
            held: &'a HeldSlug,
            plan: &'a RemovalPlan,
            instance: u32,
            opts: RemoveOptions,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(&plan.slug)?;
                remove_in_state(&self.inner, None, plan, instance, opts)
            })
        }

        fn plan_removal<'a>(
            &'a self,
            slug: &'a str,
            critical: Option<&'a BTreeMap<String, String>>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!("plan_removal:{slug}"));
                st.fails("plan_removal")?;
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(plan_in_state(&st, slug, critical))
            })
        }

        fn logs<'a>(
            &'a self,
            slug: &'a str,
            instance: u32,
            lines: usize,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<String, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let during = self.inner.lock().unwrap().during_logs.clone();
                if let Some(during) = during {
                    during();
                }
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(instance);
                st.calls.push(format!("logs:{slug}:{inst}:{lines}"));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let entries = st
                    .logs
                    .get(&(slug.to_owned(), inst))
                    .cloned()
                    .unwrap_or_default();
                if lines == 0 || entries.len() <= lines {
                    Ok(entries.join("\n"))
                } else {
                    Ok(entries[entries.len() - lines..].join("\n"))
                }
            })
        }

        fn open_session(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Box<dyn BoundContainerSession>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.fails("open_session")?;
                st.next_session += 1;
                let sid = format!("fake-session-{}", st.next_session);
                st.calls.push(format!("open_session:{sid}"));
                let session: Box<dyn BoundContainerSession> = Box::new(FakeBoundSession {
                    session_id: sid,
                    inner: Arc::clone(&self.inner),
                });
                Ok(session)
            })
        }
    }

    /// The plan for every container of the service that the state has.
    fn plan_in_state(
        st: &FakeContainerState,
        slug: &str,
        critical: Option<&BTreeMap<String, String>>,
    ) -> RemovalPlan {
        let of_service = st.details.iter().filter(|((s, _), _)| s == slug);
        let mut taken: Vec<TakenContainer> = of_service
            .map(|((_, instance), c)| TakenContainer {
                role: if *instance == 1 {
                    TakenRole::Service
                } else {
                    TakenRole::Copy
                },
                instance: *instance,
                id: c.container_id.clone(),
                mounts: c.mounts.iter().map(taken_mount).collect(),
            })
            .collect();
        let proxied = st.proxied_copies.get(slug).into_iter().flatten();
        taken.extend(proxied.map(|id| TakenContainer {
            role: TakenRole::ProxiedEarner,
            instance: 1,
            id: id.clone(),
            mounts: Vec::new(),
        }));
        if st.critical
            && let Some(own) = taken.iter_mut().find(|c| c.instance == 1)
        {
            own.mounts.push(TakenMount {
                kind: "volume".to_owned(),
                name: "data".to_owned(),
                source: "data".to_owned(),
                target: "/fake-critical".to_owned(),
            });
        }
        let mut critical = critical.cloned();
        if let Some(map) = critical.as_mut().filter(|_| st.critical) {
            map.insert("/fake-critical".to_owned(), "keys".to_owned());
        }
        RemovalPlan::of(slug, &container_name(slug, 1), critical.as_ref(), taken)
    }

    fn removal_changed() -> ContainerError {
        ContainerError::Conflict(say("go.services.removalChanged", &[]))
    }

    fn taken_mount(m: &MountSpec) -> TakenMount {
        TakenMount {
            kind: m.kind.clone(),
            name: m.source.clone(),
            source: m.source.clone(),
            target: m.target.clone(),
        }
    }

    fn remove_in_state(
        inner: &Arc<Mutex<FakeContainerState>>,
        session_id: Option<&str>,
        plan: &RemovalPlan,
        instance: u32,
        opts: RemoveOptions,
    ) -> Result<(), ContainerError> {
        let mut st = inner.lock().unwrap();
        let inst = normalize_instance(instance);
        let call = match session_id {
            Some(sid) => format!("session:{sid}:remove:{}:{inst}", plan.slug),
            None => format!("remove:{}:{inst}", plan.slug),
        };
        st.calls.push(call);
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        st.fails("remove")?;
        if opts.delete_data {
            st.calls.push(format!("delete_data:{}", plan.slug));
        }
        if opts.delete_data && plan.has_critical() && !opts.allow_critical {
            return Err(ContainerError::Conflict(plan.critical_refusal()));
        }
        let key = (plan.slug.clone(), inst);
        let opt_id = opts.container_id.as_deref().filter(|id| !id.is_empty());
        let plan_id = Some(plan.container_id.as_str()).filter(|id| !id.is_empty());
        // Both IDs name the container the caller expects; if they disagree, the plan is
        // stale and nothing may be removed.
        if let (Some(opt_id), Some(plan_id)) = (opt_id, plan_id)
            && opt_id != plan_id
        {
            return Err(ContainerError::Conflict(format!(
                "stale removal plan for {}: plan captured container {plan_id}, options name {opt_id}",
                plan.slug
            )));
        }
        let expected_id = opt_id.or(plan_id);
        // A plan that never identified a container cannot prove that the live one is
        // the container the caller saw: a primary deployed after planning would match.
        if expected_id.is_none() && st.containers.contains_key(&key) {
            return Err(ContainerError::Conflict(format!(
                "stale removal plan for {}: the plan found no container, but one is running now",
                plan.slug
            )));
        }
        if let Some(want_id) = expected_id {
            match st.containers.get(&key) {
                Some(live) if live.container_id == want_id => {}
                Some(live) => {
                    return Err(ContainerError::Conflict(format!(
                        "stale removal plan for {}: expected container {}, found {}",
                        plan.slug, want_id, live.container_id
                    )));
                }
                None => {
                    return Err(ContainerError::NotFound(format!(
                        "container {want_id} not found"
                    )));
                }
            }
        }
        st.containers.remove(&key);
        st.details.remove(&key);
        Ok(())
    }

    struct FakeBoundSession {
        session_id: String,
        inner: Arc<Mutex<FakeContainerState>>,
    }

    impl BoundContainerSession for FakeBoundSession {
        fn session_id(&self) -> &str {
            &self.session_id
        }

        fn plan_removal<'a>(
            &'a self,
            slug: &'a str,
            critical: Option<&'a BTreeMap<String, String>>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                st.calls
                    .push(format!("session:{}:plan_removal:{slug}", self.session_id));
                st.fails("plan_removal")?;
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(plan_in_state(&st, slug, critical))
            })
        }

        fn removal_report<'a>(
            &'a self,
            names: &'a [String],
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, RemovalResult> {
            Box::pin(async move {
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!(
                    "session:{}:report:{}",
                    self.session_id,
                    names.join(",")
                ));
                RemovalResult {
                    volumes_present: names.to_vec(),
                    checked: st.fail_with.is_none(),
                    cli: "docker".to_owned(),
                    engine: "fake".to_owned(),
                }
            })
        }

        fn not_wanted<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            instance: u32,
            note: StopNote<'a>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Option<String>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(slug)?;
                // As the real one: what cannot be noted does not end the removal.
                let _ = (note.mark_stopped)(&container_name(slug, instance), true);
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!(
                    "session:{}:not_wanted:{slug}:{instance}:gated={}",
                    self.session_id, note.gated
                ));
                Ok(st.fail_not_wanted.then(|| "cannot note it".to_owned()))
            })
        }

        fn remove<'a>(
            &'a self,
            held: &'a HeldSlug,
            plan: &'a RemovalPlan,
            instance: u32,
            opts: RemoveOptions,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(&plan.slug)?;
                remove_in_state(&self.inner, Some(&self.session_id), plan, instance, opts)
            })
        }

        fn copies<'a>(
            &'a self,
            slug: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Vec<u32>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                st.calls
                    .push(format!("session:{}:copies:{slug}", self.session_id));
                st.fails("copies")?;
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let mut out: Vec<u32> = st
                    .containers
                    .keys()
                    .filter(|(s, inst)| s == slug && *inst > 1)
                    .map(|(_, inst)| *inst)
                    .collect();
                out.sort_unstable();
                Ok(out)
            })
        }

        fn remove_copy<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            copy_index: u32,
            _stop_timeout_secs: u32,
            _volumes: &'a [String],
            confirmed: Option<&'a RemovalPlan>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(slug)?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!(
                    "session:{}:remove_copy:{slug}:{copy_index}",
                    self.session_id
                ));
                st.fails("remove_copy")?;
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                // Instances 0 and 1 are the primary, which is never a copy.
                if copy_index <= 1 {
                    return Err(ContainerError::Conflict(format!(
                        "copy index {copy_index} names the primary of {slug}, not a copy"
                    )));
                }
                let key = (slug.to_owned(), copy_index);
                if let (Some(plan), Some(now)) = (confirmed, st.details.get(&key))
                    && !plan.names(&now.container_id)
                {
                    return Err(removal_changed());
                }
                st.containers.remove(&key);
                st.details.remove(&key);
                Ok(())
            })
        }

        fn remove_all_proxied<'a>(
            &'a self,
            held: &'a HeldSlug,
            slug: &'a str,
            confirmed: Option<&'a RemovalPlan>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<Vec<String>, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                held.verify(slug)?;
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!(
                    "session:{}:remove_all_proxied:{slug}",
                    self.session_id
                ));
                st.fails("remove_all_proxied")?;
                if st.fail_proxied {
                    return Err(ContainerError::Failed("removal failed".to_owned()));
                }
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let ids = st.proxied_copies.get(slug).into_iter().flatten();
                if confirmed.is_some_and(|plan| ids.into_iter().any(|id| !plan.names(id))) {
                    return Err(removal_changed());
                }
                Ok(st.proxied_copies.remove(slug).unwrap_or_default())
            })
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::{FakeContainerRuntime, FakeDirectStart, open_gate};

#[cfg(test)]
mod locker_tests {
    use super::*;

    const MOMENT: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(20);

    fn is_busy<T>(got: &Result<T, ContainerError>) -> bool {
        matches!(got, Err(ContainerError::Busy(_)))
    }

    /// A lock that the other process cannot see is no lock.
    #[tokio::test]
    async fn nothing_is_locked_before_the_folder_is_known() {
        let dir = tempfile::tempdir().unwrap();
        let locker = SlugLocker::unopened();
        let early = locker.clone();
        let refused = early.try_lock("demo").map(|_| ());
        assert!(
            matches!(refused, Err(ContainerError::Unavailable(_))),
            "{refused:?}"
        );
        let refused = early.lock("demo", LONG, &CancellationToken::new()).await;
        assert!(matches!(refused, Err(ContainerError::Unavailable(_))));
        locker.open(dir.path());
        let _held = early.try_lock("demo").unwrap();
        assert!(is_busy(&locker.try_lock("demo")));
    }

    /// Two lockers on one folder are two processes to the system: each has files of its own.
    #[tokio::test]
    async fn another_locker_on_the_folder_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let (ours, theirs) = (
            SlugLocker::in_folder(dir.path()),
            SlugLocker::in_folder(dir.path()),
        );
        let open = CancellationToken::new();
        let (token, held) = theirs.try_lock("demo").unwrap();
        assert!(is_busy(&ours.try_lock("demo")));
        assert!(
            is_busy(&ours.lock("demo", MOMENT, &open).await),
            "the limit"
        );
        let closing = CancellationToken::new();
        closing.cancel();
        let ended = ours.lock("demo", LONG, &closing).await.map(|_| ());
        assert_eq!(ended, Err(ContainerError::Cancelled));
        // On one thread: a wait that blocks it would never let the other side go on.
        let (got, ()) = tokio::join!(ours.lock("demo", LONG, &open), async {
            tokio::time::sleep(MOMENT).await;
            drop(held);
        });
        let (ours_now, _guard) = got.unwrap();
        ours_now.verify("demo").unwrap();
        token.verify("demo").unwrap_err();
        assert!(is_busy(&theirs.try_lock("demo")));
    }

    /// Waiting does not cure it, and nothing is changed without the lock.
    #[tokio::test]
    async fn a_lock_that_does_not_work_is_not_busy() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("data")).unwrap();
        std::fs::write(dir.path().join("data/locks"), b"").unwrap();
        let locker = SlugLocker::in_folder(dir.path());
        let refused = locker.try_lock("demo").map(|_| ());
        assert!(
            matches!(refused, Err(ContainerError::Failed(_))),
            "{refused:?}"
        );
        let refused = locker.lock("demo", LONG, &CancellationToken::new()).await;
        assert!(matches!(refused, Err(ContainerError::Failed(_))));
    }
}

#[cfg(test)]
mod wait_tests {
    use super::*;

    /// What waits is asked at once, also without any time, and not again after its time.
    #[tokio::test(start_paused = true)]
    async fn nothing_is_taken_after_the_limit() {
        let cancel = CancellationToken::new();
        for (free_at, limit, taken) in [(1, 0, true), (2, 50, false), (2, 250, true)] {
            let mut asked = 0;
            let poll = || {
                asked += 1;
                Ok((asked >= free_at).then_some(()))
            };
            let got = wait_for_lock(poll, Duration::from_millis(limit), &cancel).await;
            assert_eq!(got.unwrap().is_some(), taken, "{free_at} {limit}");
        }
    }
}
