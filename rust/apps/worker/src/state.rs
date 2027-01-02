//! Shared live runtime state for the authenticated 8081 worker HTTP listener.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use cashpilot_catalog::Catalog;
use cashpilot_config::secrets::Secret;
use cashpilot_health::{Docker as HealthDocker, Heartbeat, HeartbeatError, Worker as WorkerHealth};
use cashpilot_server_auth::ct_eq_secret;
use cashpilot_worker_api::observations::Resume;
use cashpilot_worker_runtime::{
    DEFAULT_DOCKER_HOST, DockerClient, DockerEndpoint, DockerError, MANAGED_LABEL,
    PROXY_POLICY_DIGEST_PATH, PROXY_SOCKET_DIR,
};
use serde_json::{Value, json};

use crate::{
    DEFAULT_WORKER_PORT, WorkerAuthConfig, WorkerAuthError, WorkerAuthKind,
    guards::{SlugWork, labels, name_of},
    heartbeat::{self, HeartbeatRuntimeState},
    layers::LayersCache,
    step_up::NonceReplayStore,
};

pub use crate::guards::{LABEL_INSTANCE, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE};
pub const LABEL_DEPLOYED_BY: &str = "cashpilot.deployed-by";
pub const LABEL_CATEGORY: &str = "cashpilot.category";
pub const ISOLATION_NETWORK: &str = "cashpilot-isolated";
pub const MAX_INSTANCES: i64 = 10;

/// Scope of a Docker container-listing outage (`orchestrator._docker_listing_failed`).
/// A working `Managed` listing ends only an outage that a `Managed` listing opened, never
/// a wider `Status` outage opened by a full status read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListingOutageScope {
    Status,
    Managed,
}

/// Live health observation state (never calls Docker on `GET /api/health`, matching
/// `app/worker_api.py:4183-4186`).
#[derive(Debug, Clone)]
pub struct HealthTracker {
    pub docker_unreachable_since: Option<Instant>,
    /// A container listing failed (`orchestrator._docker_listing_failed`): only a listing of
    /// the same or wider scope that works ends the outage, never a ping or narrower listing.
    pub docker_listing_failed: Option<ListingOutageScope>,
    /// The last `/_ping` failed: only a ping that works ends the outage, never another answer
    /// or a listing. 3.x pings before every Docker call, so there a failed ping stops them all.
    pub docker_ping_failed: bool,
    /// Docker failed a call in this outage. `docker_unreachable_since` is also set at the start,
    /// before the first call, and the end of that wait is no recovery.
    docker_failure_seen: bool,
    /// Since when the fence guard cannot read at least one gated node. A ping or a listing says
    /// nothing about that node, so only a guard pass that read every node ends it.
    pub guard_unread_since: Option<Instant>,
    pub ui_connected: bool,
    pub last_heartbeat: String,
    pub last_heartbeat_ok: Instant,
    pub consecutive_heartbeat_failures: u64,
    pub last_error: Option<HeartbeatError>,
    pub last_error_text: String,
}

impl Default for HealthTracker {
    fn default() -> Self {
        Self {
            docker_unreachable_since: None,
            docker_listing_failed: None,
            docker_ping_failed: false,
            docker_failure_seen: false,
            guard_unread_since: None,
            ui_connected: false,
            last_heartbeat: "never".to_owned(),
            last_heartbeat_ok: Instant::now(),
            consecutive_heartbeat_failures: 0,
            last_error: None,
            last_error_text: String::new(),
        }
    }
}

impl HealthTracker {
    /// Docker failed a call: start the outage, and log it once (`_mark_docker_unavailable`).
    /// The start already says that Docker does not answer, so a failure there is not repeated.
    fn docker_failed(&mut self, error: &DockerError) {
        use std::io::Write;
        if self.docker_unreachable_since.is_none() {
            self.docker_unreachable_since = Some(Instant::now());
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Docker became unreachable: {error}. This worker cannot manage its \
                 containers until Docker answers again."
            );
        }
        self.docker_failure_seen = true;
    }

    /// The outage is over: log it once (`_mark_docker_available`, `_mark_docker_listed`).
    fn docker_answers(&mut self) {
        use std::io::Write;
        self.docker_unreachable_since = None;
        if std::mem::take(&mut self.docker_failure_seen) {
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Docker is reachable again. This worker manages its containers again."
            );
        }
    }
}

/// A guard hold reason carrying both English text and its structured i18n wire form
/// (`{"code": "reason....", "params": {...}}`), matching `app/i18n/__init__.py:Reason`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldReason {
    pub text: String,
    pub wire: Option<Value>,
}

impl HeldReason {
    pub fn coded(code: &str, params: Value) -> Self {
        let text = crate::i18n::t(code, params.clone());
        let wire = code
            .starts_with("reason.")
            .then(|| json!({"code": code, "params": params}));
        Self { text, wire }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            wire: None,
        }
    }

    /// Render this reason in the current request/task locale, falling back to `self.text`.
    pub fn localized(&self) -> String {
        if let Some(obj) = self.wire.as_ref().and_then(Value::as_object)
            && let Some(code) = obj.get("code").and_then(Value::as_str)
            && let Some(params) = obj.get("params")
        {
            return crate::i18n::t(code, params.clone());
        }
        self.text.clone()
    }

    /// Build a `reason.held.stop_failed` reason whose inner reason is translated in the
    /// active locale alongside the outer message (3.x `reword` has no nested reason wire form).
    pub fn stop_failed(inner: &HeldReason, error: &str) -> Self {
        let translated_inner = inner.localized();
        HeldReason::coded(
            "reason.held.stop_failed",
            json!({"reason": translated_inner, "error": error}),
        )
    }
}

/// Live LAN-isolation state matching `app/lan_fence.py:status()`.
#[derive(Debug, Clone)]
pub struct IsolationState {
    pub mode: Option<String>,
    pub network: Option<String>,
    pub earners_outside: Vec<String>,
    pub earners_outside_restarting: Vec<String>,
    pub earners_outside_stopped: Vec<String>,
    pub fence: Value,
    pub guard: Value,
    /// Structured wire reasons (`{"code", "params"}`) paired with `guard` by container name.
    pub guard_reasons: std::collections::BTreeMap<String, Value>,
    pub unfenced: Vec<Value>,
}

impl Default for IsolationState {
    fn default() -> Self {
        Self {
            mode: None,
            network: None,
            earners_outside: Vec::new(),
            earners_outside_restarting: Vec::new(),
            earners_outside_stopped: Vec::new(),
            fence: json!({"state": "n/a", "backend": null, "error": "", "applied_at": null}),
            guard: json!({}),
            guard_reasons: std::collections::BTreeMap::new(),
            unfenced: Vec::new(),
        }
    }
}

impl IsolationState {
    pub fn to_json(&self) -> Value {
        json!({
            "mode": self.mode,
            "network": self.network,
            "fence": self.fence,
            "earners_outside": self.earners_outside,
            "earners_outside_restarting": self.earners_outside_restarting,
            "earners_outside_stopped": self.earners_outside_stopped,
            "guard": self.guard,
            "unfenced": self.unfenced,
        })
    }

    /// Read both English text and structured wire reason for `name` atomically under one lock.
    pub fn held_entry(&self, name: &str) -> Option<(String, Option<Value>)> {
        let text = self.guard.get(name)?.as_str()?.to_owned();
        if text.is_empty() {
            return None;
        }
        let wire = self.guard_reasons.get(name).cloned();
        Some((text, wire))
    }

    pub fn clear_guard(&mut self) {
        self.guard = json!({});
        self.guard_reasons.clear();
    }
}

/// The time from the start of the background loops until Docker answered and the LAN fence was
/// set up once. A heartbeat sent in that time knows neither, so the end of it asks for another.
#[derive(Default)]
pub struct Startup {
    phase: AtomicU8,
    report_now: tokio::sync::Notify,
}

impl Startup {
    const OVER: u8 = 0;
    const RUNNING: u8 = 1;
    const REPORTED: u8 = 2;

    pub fn begin(&self) {
        self.phase.store(Self::RUNNING, Ordering::SeqCst);
    }

    /// Whether the worker is still starting, for the heartbeat that is about to look at Docker.
    pub fn note_report(&self) -> bool {
        let _ = self.phase.compare_exchange(
            Self::RUNNING,
            Self::REPORTED,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        self.phase.load(Ordering::SeqCst) == Self::REPORTED
    }

    pub fn end(&self) {
        if self.phase.swap(Self::OVER, Ordering::SeqCst) == Self::REPORTED {
            self.report_now.notify_one();
        }
    }

    /// Resolves when a heartbeat should go out before its interval has passed.
    pub async fn report_due(&self) {
        self.report_now.notified().await;
    }
}

/// Shared state injected into the live 8081 worker Axum router.
pub struct WorkerState {
    pub auth: RwLock<WorkerAuthConfig>,
    pub enroll_token: Option<Secret>,
    /// `<fleet_dir>/.fleet_key`, for a worker that has neither an enrollment token nor an
    /// explicit shared key. The server writes this file on its first start, which can be after
    /// this worker has started.
    pub shared_key_file: Option<PathBuf>,
    pub shared_key_error_logged: AtomicBool,
    pub docker: DockerClient,
    pub docker_host: String,
    pub worker_port: u16,
    pub client_id: String,
    pub data_dir: PathBuf,
    pub ui_url: String,
    pub egress_detect_off: bool,
    pub egress_ip_override: Option<String>,
    pub egress_ip_url: Option<String>,
    pub worker_network_env: Option<String>,
    pub proxied_only: bool,
    pub drift_warnings_enabled: bool,
    pub container_runtime: Option<String>,
    pub container_runtime_overrides: BTreeMap<String, String>,
    pub container_runtime_overrides_error: Option<String>,
    pub container_network: Option<String>,
    pub helper_image: Option<String>,
    /// Invalid resolver settings matter only on a custom bridge.
    pub container_dns: Result<Option<Vec<String>>, ()>,
    pub isolation_env: String,
    pub secure_vm_of: Option<String>,
    pub secure_vm_ask_dir: PathBuf,
    pub version: String,
    pub docker_proxied: bool,
    pub health: Mutex<HealthTracker>,
    pub isolation: Mutex<IsolationState>,
    pub fence: crate::lan_fence::FenceRuntime,
    pub desktops: crate::desktops::Desktops,
    pub layers: LayersCache,
    /// Cached full status rows (`orchestrator._status_cache`, 600 s max age).
    pub status_cache: Mutex<Option<(Instant, Vec<Value>)>>,
    pub identity_values: Mutex<HashMap<String, HashMap<String, String>>>,
    pub start_retried_at: Mutex<HashMap<String, Instant>>,
    pub heartbeat_state: Mutex<HeartbeatRuntimeState>,
    pub http_client: reqwest::Client,
    pub copy_deploys: Mutex<HashMap<(String, i64), usize>>,
    pub copy_starts: Mutex<HashMap<(String, i64), usize>>,
    pub copy_removals: Mutex<HashMap<(String, i64), usize>>,
    pub isolation_check_busy: AtomicBool,
    pub gvisor_check_busy: AtomicBool,
    pub self_update_busy: AtomicBool,
    /// Timeout for the socketless `docker compose config` self-update preflight (60 s).
    pub self_update_preflight_timeout: Duration,
    /// Deadline for `POST /api/containers/{slug}/image-check` pulls (`orchestrator.check_image`, 900s).
    pub image_check_timeout: std::time::Duration,
    pub step_up_nonces: NonceReplayStore,
    pub proxy_start_key: [u8; 32],
    /// This worker's own catalog (the bundled `services/`), which every guard reads.
    pub catalog: Arc<Catalog>,
    /// `socket.gethostname()`: how `_self_container` finds the worker's own container.
    pub hostname: String,
    /// `CASHPILOT_UPGRADE_MODE` as set (None when unset).
    pub upgrade_mode: Option<String>,
    /// The host's raw Docker socket path, as the compose files mount it.
    pub raw_socket: PathBuf,
    /// Host GPU sysfs / DRM / container marker paths (overridable in tests).
    pub gpu_sysfs_root: PathBuf,
    pub gpu_osrelease_path: PathBuf,
    pub gpu_dri_dir: PathBuf,
    pub gpu_dockerenv_path: PathBuf,
    pub gpu_os_override: Option<String>,
    /// Operator-configured LAN miners (`CASHPILOT_MINERS`, `app/miner_read.py`).
    pub miner_targets: Vec<crate::miner_read::MinerTarget>,
    pub miner_errors: Vec<String>,
    pub miner_errors_logged: AtomicBool,
    pub startup: Startup,
    pub miner_snapshot: Mutex<Option<Value>>,
    pub miner_reader: Arc<crate::miner_read::MinerReader>,
    pub miner_interval: Duration,
    /// Activity sampling state (`app/activity.py`, off until enabled by the UI).
    pub activity: crate::activity::ActivityRuntime,
    /// Where the socket proxy writes its policy digest (`CP_PROXY_DIGEST_PATH`).
    pub proxy_digest_path: PathBuf,
    pub slug_work: Mutex<SlugWork>,
    pub route_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Proxied-copy runtime state (`app/proxy_tunnel.py`).
    pub proxied: crate::proxy_tunnel::ProxyTunnelState,
    /// `orchestrator.GATED_DEPLOY_LOCK`.
    ///
    /// Canonical lock acquisition order across all worker operations (never invert, never take twice):
    /// - Non-blocking entry guards (never wait on another lock, so they cannot deadlock):
    ///   `restore_lock` (`try_lock`) and `slug_work` claims (`claim_slug`, synchronous mutex, immediately released).
    /// - Blocking async locks:
    ///   `route_locks(slug)` -> `proxied.proxy_lock(proxy_id)` -> `gated_lock` -> `proxied.swap_lock` -> `fence.helper_lock`.
    ///   - Direct deploy / restart: `route_locks(slug)` -> `slug_work` claim -> `gated_lock` -> `fence.helper_lock`.
    ///   - Proxied deploy / start: `route_locks(slug)` -> `proxied.proxy_lock(proxy_id)` -> `slug_work` claim -> `proxied.swap_lock` -> `fence.helper_lock`.
    ///   - Proxied stop / restart / remove: `proxied.proxy_lock(proxy_id)` -> `slug_work` claim (remove) -> `proxied.swap_lock`.
    ///   - Restore: `restore_lock` (`try_lock`) -> `slug_work` claim -> `route_locks(slug)` -> `gated_lock` -> `fence.helper_lock`.
    ///   - Backup: `slug_work` claim -> `route_locks(slug)` (`try_lock`).
    ///   - Direct remove: `slug_work` claim -> `gated_lock` (when gated) -> `fence.helper_lock`.
    ///   - Guard / reconcile: `gated_lock` (`try_lock` in guard) -> `fence.helper_lock`.
    ///   - Heartbeat / proxied status: `proxied.swap_lock` -> `proxied.proxy_lock(proxy_id)` (`try_lock` only).
    /// - Leaf synchronous mutexes (never held across `.await`, never acquire another lock):
    ///   `ROUTED_FILE_LOCK`, `proxied.held_lock`, `proxied.deploy_locks`, `restore_mark_lock`,
    ///   `restore_mark_unwritten`, `fence.*`, `isolation`, `step_up_nonces`.
    pub gated_lock: tokio::sync::Mutex<()>,
    /// `orchestrator._RESTORE_LOCK`: one state restore at a time on a box.
    pub restore_lock: tokio::sync::Mutex<()>,
    /// `orchestrator._RESTORE_MARK_LOCK`: serializes `.restore_unfinished` reads and writes.
    pub restore_mark_lock: Mutex<()>,
    /// `orchestrator._RESTORE_MARK_UNWRITTEN`: in-process holds when the disk mark could not be written.
    pub restore_mark_unwritten: Mutex<HashMap<String, bool>>,
    /// Test-only fault trigger for verifying panic handling before/after restore writes.
    #[cfg(feature = "fault-injection")]
    pub restore_fault: Mutex<Option<crate::restore::RestoreFault>>,
    /// Where the next health-probe batch starts (`health_probe._resume*`).
    pub probe_resume: tokio::sync::Mutex<Resume>,
    /// The health probe's reads in flight (`health_probe._slots`).
    pub probe_slots: Arc<tokio::sync::Semaphore>,
    /// Latched shutdown signal set on SIGTERM / Ctrl-C so background cleanup tasks cancel reads
    /// and finish unpausing before the runtime exits.
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    next_cleanup_id: AtomicU64,
    cleanup_tasks: Mutex<HashMap<u64, CleanupTaskEntry>>,
    /// Detached background loop rounds (fence reconcile, guard, direct-earner hold, failed starts)
    /// tracked so shutdown drains or aborts them within its bound instead of leaking tasks.
    in_flight_rounds: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Upper bound for waiting on tracked cleanup tasks during shutdown.
    pub cleanup_drain_timeout: Duration,
    /// How long a start waits for the route lock. The dashboards give a start 30 s, so the
    /// answer must come before that.
    pub start_wait: Duration,
    /// Optional fixed Unix epoch nanoseconds for deterministic time-boundary tests.
    pub clock_override_ns: Option<i128>,
    /// Shared background image pulls keyed by image ref (`orchestrator._PULLS`).
    image_pulls: Mutex<HashMap<String, SharedImagePull>>,
    /// Explicit test override for `CASHPILOT_EARNER_SECRETS` (`"file"` or `"env"`, empty when unset).
    pub earner_secrets_mode: String,
    /// Raw explicit `CASHPILOT_EARNER_SECRETS` env value (`None` when unset so the worker chooses).
    pub earner_secrets_setting: Option<String>,
    /// Last mode decided by `secret_env::resolve_for_state` when `CASHPILOT_EARNER_SECRETS` is unset.
    pub earner_secrets_resolved: Mutex<Option<String>>,
    /// Path to the `cashpilot-env` static shim binary (`CASHPILOT_SHIM_BINARY`).
    pub shim_binary: PathBuf,
    /// `CASHPILOT_PIDS_LIMIT` (default 512).
    pub pids_limit: i64,
    /// Raw `CASHPILOT_CONTAINER_RUNTIME_OVERRIDES` value, validated at deploy time.
    pub container_runtime_overrides_raw: String,
    /// `constants.DEPLOY_DEADLINE_SECONDS` (3600 s).
    pub deploy_deadline: Duration,
    /// Window during which a second caller joins an in-flight shared image pull (3600 s).
    pub pull_join_window: Duration,
    /// `constants.START_SETTLE_SECONDS` (120 s).
    pub start_settle_timeout: Duration,
    /// Poll interval during `_settle` (5 s).
    pub settle_poll_interval: Duration,
    /// Grace period at the end of `_settle` (30 s).
    pub settle_grace: Duration,
    /// Delay between `_stays_running` looks after an image-update rollback (2.5 s).
    pub restart_look_step: Duration,
    /// `CASHPILOT_ALLOWED_VOLUME_ROOTS` (`:`-separated host directories opted into bind mounts).
    pub allowed_volume_roots_env: String,
    /// `CASHPILOT_PROXY_BIND_MOUNTS` (`,`-separated exact host paths allowed through the proxy).
    pub proxy_bind_mounts_env: String,
    /// `CASHPILOT_COMPOSE_DIR` (compose directory that containers may never bind).
    pub compose_dir_env: String,
}

struct SharedImagePull {
    started_at: Instant,
    done: tokio::sync::watch::Receiver<Option<Result<(), DockerError>>>,
    abort: tokio::task::AbortHandle,
}

struct CleanupTaskEntry {
    container_name: Arc<Mutex<String>>,
    pause_active: Arc<AtomicBool>,
    done: tokio::sync::watch::Receiver<bool>,
}

/// Keeps a backup/verify cleanup task registered in [`WorkerState`] until the task finishes
/// (including unpause and guard release) or panics.
pub struct CleanupTaskGuard {
    state: Arc<WorkerState>,
    id: u64,
    container_name: Arc<Mutex<String>>,
    pause_active: Arc<AtomicBool>,
    done_tx: tokio::sync::watch::Sender<bool>,
}

impl CleanupTaskGuard {
    pub fn set_container_name(&self, name: &str) {
        if !name.is_empty() {
            *self
                .container_name
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = name.to_owned();
        }
    }

    pub fn set_pause_active(&self, active: bool) {
        self.pause_active.store(active, Ordering::SeqCst);
    }
}

impl Drop for CleanupTaskGuard {
    fn drop(&mut self) {
        let _ = self.done_tx.send_replace(true);
        self.state
            .cleanup_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

/// Format the shutdown-drain timeout message for a tracked cleanup task.
pub fn format_shutdown_timeout(name: &str, bound: Duration) -> String {
    if name.starts_with("deploy:") {
        format!(
            "ERROR: shutdown timed out after {:.1}s waiting for {name} to finish",
            bound.as_secs_f64()
        )
    } else if name == crate::activity::PROBE_CLEANUP {
        format!(
            "ERROR: shutdown timed out after {:.1}s removing {name}; containers named cashpilot-activity-probe-* may be left behind",
            bound.as_secs_f64()
        )
    } else {
        format!(
            "ERROR: shutdown timed out after {:.1}s waiting for backup cleanup of {name}; container may still be PAUSED",
            bound.as_secs_f64()
        )
    }
}

/// The catalog the worker image ships, as 3.x's worker reads `services/`.
pub fn bundled_catalog() -> Arc<Catalog> {
    static CATALOG: LazyLock<Arc<Catalog>> = LazyLock::new(|| {
        let loaded = Catalog::load_entries(
            cashpilot_bundled_assets::service_entries().map(|(p, b)| (PathBuf::from(p), b)),
            cashpilot_bundled_assets::ratings_yml(),
        );
        Arc::new(loaded.unwrap_or_else(|_| {
            Catalog::load_entries(std::iter::empty(), Some(b"{}".as_slice()))
                .expect("an empty catalog always loads")
        }))
    });
    CATALOG.clone()
}

/// `socket.gethostname()` on the Linux host the worker runs on.
fn own_hostname() -> String {
    ["/proc/sys/kernel/hostname", "/etc/hostname"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

impl WorkerState {
    pub fn new(auth: WorkerAuthConfig, docker: DockerClient) -> Self {
        let docker_proxied = matches!(
            docker.endpoint(),
            DockerEndpoint::Unix(p) if p.parent().is_some_and(|d| d.starts_with(PROXY_SOCKET_DIR))
        );
        let client_id = auth.worker_name.clone();
        let mut proxy_start_key = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut proxy_start_key)
            .expect("CSPRNG failed");
        let http_client = heartbeat::build_http_client()
            .expect("production worker TLS HTTP client must build cleanly");
        Self {
            auth: RwLock::new(auth),
            enroll_token: None,
            shared_key_file: None,
            shared_key_error_logged: AtomicBool::new(false),
            docker,
            docker_host: DEFAULT_DOCKER_HOST.to_owned(),
            worker_port: DEFAULT_WORKER_PORT,
            client_id,
            data_dir: PathBuf::from("/data"),
            ui_url: String::new(),
            egress_detect_off: false,
            egress_ip_override: None,
            egress_ip_url: None,
            worker_network_env: None,
            proxied_only: false,
            drift_warnings_enabled: true,
            container_runtime: None,
            container_runtime_overrides: BTreeMap::new(),
            container_runtime_overrides_error: None,
            container_network: None,
            helper_image: None,
            container_dns: Ok(None),
            isolation_env: "auto".to_owned(),
            secure_vm_of: None,
            secure_vm_ask_dir: PathBuf::from("/run/cashpilot-vm-ask"),
            version: crate::read_routes::release_current(),
            docker_proxied,
            health: Mutex::new(HealthTracker::default()),
            isolation: Mutex::new(IsolationState::default()),
            fence: crate::lan_fence::FenceRuntime::default(),
            desktops: crate::desktops::Desktops::default(),
            layers: LayersCache::default(),
            status_cache: Mutex::new(None),
            identity_values: Mutex::new(HashMap::new()),
            start_retried_at: Mutex::new(HashMap::new()),
            heartbeat_state: Mutex::new(HeartbeatRuntimeState::default()),
            http_client,
            copy_deploys: Mutex::new(HashMap::new()),
            copy_starts: Mutex::new(HashMap::new()),
            copy_removals: Mutex::new(HashMap::new()),
            isolation_check_busy: AtomicBool::new(false),
            gvisor_check_busy: AtomicBool::new(false),
            self_update_busy: AtomicBool::new(false),
            self_update_preflight_timeout: crate::self_update::DEFAULT_PREFLIGHT_TIMEOUT,
            image_check_timeout: DockerClient::IMAGE_CHECK_PULL_TIMEOUT,
            step_up_nonces: NonceReplayStore::default(),
            proxy_start_key,
            catalog: bundled_catalog(),
            hostname: own_hostname(),
            upgrade_mode: None,
            raw_socket: PathBuf::from("/var/run/docker.sock"),
            gpu_sysfs_root: PathBuf::from("/sys"),
            gpu_osrelease_path: PathBuf::from("/proc/sys/kernel/osrelease"),
            gpu_dri_dir: PathBuf::from("/dev/dri"),
            gpu_dockerenv_path: PathBuf::from("/.dockerenv"),
            gpu_os_override: None,
            miner_targets: Vec::new(),
            miner_errors: Vec::new(),
            miner_errors_logged: AtomicBool::new(false),
            startup: Startup::default(),
            miner_snapshot: Mutex::new(None),
            miner_reader: Arc::new(crate::miner_read::MinerReader::default()),
            miner_interval: crate::miner_read::READ_INTERVAL,
            activity: crate::activity::ActivityRuntime::default(),
            proxy_digest_path: PathBuf::from(PROXY_POLICY_DIGEST_PATH),
            slug_work: Mutex::new(SlugWork::default()),
            route_locks: Mutex::new(HashMap::new()),
            proxied: crate::proxy_tunnel::ProxyTunnelState::default(),
            gated_lock: tokio::sync::Mutex::new(()),
            restore_lock: tokio::sync::Mutex::new(()),
            restore_mark_lock: Mutex::new(()),
            restore_mark_unwritten: Mutex::new(HashMap::new()),
            #[cfg(feature = "fault-injection")]
            restore_fault: Mutex::new(None),
            probe_resume: tokio::sync::Mutex::new(Resume::default()),
            probe_slots: Arc::new(tokio::sync::Semaphore::new(4)),
            shutdown_tx: tokio::sync::watch::channel(false).0,
            next_cleanup_id: AtomicU64::new(1),
            cleanup_tasks: Mutex::new(HashMap::new()),
            in_flight_rounds: Mutex::new(Vec::new()),
            cleanup_drain_timeout: Duration::from_secs(120),
            start_wait: Duration::from_secs(20),
            clock_override_ns: None,
            image_pulls: Mutex::new(HashMap::new()),
            earner_secrets_mode: String::new(),
            earner_secrets_setting: None,
            earner_secrets_resolved: Mutex::new(None),
            shim_binary: crate::secret_env::default_shim_path(),
            pids_limit: 512,
            container_runtime_overrides_raw: String::new(),
            deploy_deadline: Duration::from_secs(3600),
            pull_join_window: Duration::from_secs(3600),
            start_settle_timeout: Duration::from_secs(120),
            settle_poll_interval: Duration::from_secs(5),
            settle_grace: Duration::from_secs(30),
            restart_look_step: Duration::from_millis(2500),
            allowed_volume_roots_env: String::new(),
            proxy_bind_mounts_env: String::new(),
            compose_dir_env: String::new(),
        }
    }

    /// Run or join a background image pull for `image_ref` (`orchestrator.py:1280-1296`).
    /// The pull continues past a caller's deadline or disconnect, the next check within one hour
    /// joins it rather than pulling twice, and worker shutdown cancels it cleanly.
    pub async fn pull_image_shared(
        &self,
        image_ref: &str,
        deadline: Duration,
    ) -> Result<(), DockerError> {
        if self.is_shutting_down() {
            return Err(DockerError::Connect("worker is shutting down".into()));
        }
        let mut done_rx = {
            let mut pulls = self.image_pulls.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = pulls.get(image_ref)
                && existing.done.borrow().is_none()
                && existing.started_at.elapsed() < self.pull_join_window
            {
                existing.done.clone()
            } else {
                let (tx, rx) = tokio::sync::watch::channel(None);
                let docker_bg = self.docker.clone();
                let image_bg = image_ref.to_owned();
                let mut shutdown_rx = self.shutdown_rx();
                let handle = tokio::spawn(async move {
                    let res = tokio::select! {
                        biased;
                        _ = shutdown_rx.wait_for(|stop| *stop) => {
                            Err(DockerError::Connect("worker is shutting down".into()))
                        }
                        res = docker_bg.pull_image_stream(&image_bg) => res,
                    };
                    let _ = tx.send_replace(Some(res));
                });
                pulls.insert(
                    image_ref.to_owned(),
                    SharedImagePull {
                        started_at: Instant::now(),
                        done: rx.clone(),
                        abort: handle.abort_handle(),
                    },
                );
                rx
            }
        };
        match tokio::time::timeout(deadline, done_rx.wait_for(|v| v.is_some())).await {
            Ok(Ok(guard)) => guard
                .clone()
                .unwrap_or(Err(DockerError::Protocol("missing pull result".into()))),
            Ok(Err(_)) => Err(DockerError::Protocol("image pull task ended".into())),
            Err(_) => Err(DockerError::Timeout),
        }
    }

    pub fn now_epoch_nanos(&self) -> i128 {
        self.clock_override_ns.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as i128
        })
    }

    pub fn shutdown_rx(&self) -> tokio::sync::watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn is_shutting_down(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    pub fn has_miners_configured(&self) -> bool {
        !self.miner_targets.is_empty() || !self.miner_errors.is_empty()
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send_replace(true);
    }

    /// Track a detached background loop round so `LoopHandles::shutdown` can drain or abort it.
    pub fn track_background_round(&self, handle: tokio::task::JoinHandle<()>) {
        let mut rounds = self
            .in_flight_rounds
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        rounds.retain(|h| !h.is_finished());
        rounds.push(handle);
    }

    /// Abort any tracked detached loop rounds without waiting (used on `LoopHandles::drop`).
    pub fn abort_background_rounds(&self) {
        let rounds = std::mem::take(
            &mut *self
                .in_flight_rounds
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        for handle in rounds {
            handle.abort();
        }
    }

    /// Wait for tracked detached loop rounds until `deadline`, aborting any that do not finish.
    pub async fn drain_background_rounds(&self, deadline: tokio::time::Instant) {
        // A round can hand its last step to a new task while it is waited for.
        loop {
            let rounds = std::mem::take(
                &mut *self
                    .in_flight_rounds
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()),
            );
            if rounds.is_empty() {
                return;
            }
            for mut handle in rounds {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero()
                    || tokio::time::timeout(remaining, &mut handle).await.is_err()
                {
                    handle.abort();
                    let _ = handle.await;
                }
            }
        }
    }

    /// Log immediately on SIGTERM/shutdown every container that is currently paused or has a
    /// pause in flight, so the operator still has the name if the process is killed before
    /// unpause completes.
    pub fn log_active_paused_containers(&self) {
        let mut names: Vec<String> = {
            let tasks = self.cleanup_tasks.lock().unwrap_or_else(|e| e.into_inner());
            tasks
                .values()
                .filter(|entry| !*entry.done.borrow() && entry.pause_active.load(Ordering::SeqCst))
                .map(|entry| {
                    entry
                        .container_name
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                })
                .collect()
        };
        names.sort();
        for name in names {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: shutdown requested while {name} is paused or pausing for backup; attempting unpause (if killed before completion, run: docker unpause {name})"
            );
        }
    }

    pub fn register_cleanup_task(
        self: &Arc<Self>,
        initial_label: impl Into<String>,
    ) -> CleanupTaskGuard {
        let id = self.next_cleanup_id.fetch_add(1, Ordering::Relaxed);
        let container_name = Arc::new(Mutex::new(initial_label.into()));
        let pause_active = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        self.cleanup_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                id,
                CleanupTaskEntry {
                    container_name: container_name.clone(),
                    pause_active: pause_active.clone(),
                    done: done_rx,
                },
            );
        CleanupTaskGuard {
            state: self.clone(),
            id,
            container_name,
            pause_active,
            done_tx,
        }
    }

    /// Wait for all tracked backup/verify cleanup tasks to finish (including unpause) up to
    /// `bound`. Logs an error naming every unfinished container if the bound is hit and returns
    /// those container names.
    pub async fn drain_cleanup_tasks(&self, bound: Duration) -> Vec<String> {
        {
            let mut pulls = self.image_pulls.lock().unwrap_or_else(|e| e.into_inner());
            for (_, entry) in pulls.drain() {
                entry.abort.abort();
            }
        }
        let deadline = tokio::time::Instant::now() + bound;
        loop {
            let pending: Vec<tokio::sync::watch::Receiver<bool>> = {
                let tasks = self.cleanup_tasks.lock().unwrap_or_else(|e| e.into_inner());
                tasks
                    .values()
                    .filter(|entry| !*entry.done.borrow())
                    .map(|entry| entry.done.clone())
                    .collect()
            };
            if pending.is_empty() {
                return Vec::new();
            }
            for mut done in pending {
                if tokio::time::timeout_at(deadline, done.wait_for(|finished| *finished))
                    .await
                    .is_err()
                {
                    let mut stuck: Vec<String> = {
                        let tasks = self.cleanup_tasks.lock().unwrap_or_else(|e| e.into_inner());
                        tasks
                            .values()
                            .filter(|entry| !*entry.done.borrow())
                            .map(|entry| {
                                entry
                                    .container_name
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .clone()
                            })
                            .collect()
                    };
                    stuck.sort();
                    for name in &stuck {
                        use std::io::Write;
                        let msg = format_shutdown_timeout(name, bound);
                        let _ = writeln!(std::io::stderr(), "{msg}");
                    }
                    return stuck;
                }
            }
        }
    }

    /// Construct a default `WorkerState` with the default Docker endpoint (used by
    /// `build_worker_router` when no explicit `DockerClient` is supplied).
    pub fn with_default_docker(auth: WorkerAuthConfig) -> Self {
        let docker = DockerClient::from_host(DEFAULT_DOCKER_HOST).unwrap_or_else(|_| {
            DockerClient::new(DockerEndpoint::Tcp {
                host: "127.0.0.1".to_owned(),
                port: 2375,
            })
        });
        Self::new(auth, docker)
    }

    pub fn record_docker_result<T>(&self, res: &Result<T, DockerError>) {
        let mut tracker = self.health.lock().unwrap_or_else(|e| e.into_inner());
        match res {
            // A response too large to keep is still Docker answering.
            Ok(_)
            | Err(
                DockerError::NotFound(_)
                | DockerError::Api { .. }
                | DockerError::ResponseTooLarge { .. },
            ) => {
                // `_mark_docker_available`: an answer does not end a listing or ping outage.
                if tracker.docker_listing_failed.is_none() && !tracker.docker_ping_failed {
                    tracker.docker_answers();
                }
            }
            Err(
                error @ (DockerError::Connect(_)
                | DockerError::Timeout
                | DockerError::Protocol(_)
                | DockerError::InvalidEndpoint(_)),
            ) => tracker.docker_failed(error),
        }
    }

    /// The outcome of a container listing (`_mark_listing_failed` / `_mark_docker_listed`).
    /// A `Managed` success never clears an open `Status` outage; only a `Status` success does.
    pub fn record_listing_result_scoped<T>(
        &self,
        res: &Result<T, DockerError>,
        scope: ListingOutageScope,
    ) {
        let mut tracker = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let Err(error) = res else {
            if scope == ListingOutageScope::Managed
                && tracker.docker_listing_failed == Some(ListingOutageScope::Status)
            {
                return;
            }
            tracker.docker_listing_failed = None;
            if !tracker.docker_ping_failed {
                tracker.docker_answers();
            }
            return;
        };
        if tracker.docker_listing_failed != Some(ListingOutageScope::Status) {
            tracker.docker_listing_failed = Some(scope);
        }
        tracker.docker_failed(error);
    }

    /// Convenience wrapper for full `Status`-scoped container listings.
    pub fn record_listing_result<T>(&self, res: &Result<T, DockerError>) {
        self.record_listing_result_scoped(res, ListingOutageScope::Status);
    }

    /// Outcome of a `/_ping` call (`app/orchestrator.py:224-246`): any failure — including
    /// HTTP 500 (`DockerError::Api`) — counts as a Docker outage in `/api/health` until a ping works.
    pub fn record_ping_result<T>(&self, res: &Result<T, DockerError>) {
        let mut tracker = self.health.lock().unwrap_or_else(|e| e.into_inner());
        tracker.docker_ping_failed = res.is_err();
        match res {
            Ok(_) => {
                if tracker.docker_listing_failed.is_none() {
                    tracker.docker_answers();
                }
            }
            Err(error) => tracker.docker_failed(error),
        }
    }

    /// One look at Docker, as 3.x's start, wait-for-Docker, guard and fence loops take it, so
    /// `/api/health` sees an outage even when nothing else calls Docker: a ping, then, while a
    /// listing outage is open, the light full status read again (`_recheck_status_listing`,
    /// which never populates the status cache).
    pub async fn observe_docker(self: &Arc<Self>) {
        let ping = self.docker.ping().await;
        self.record_ping_result(&ping);
        let listing_failed = self
            .health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .docker_listing_failed;
        if listing_failed.is_some() {
            let _ = crate::status::collect_status_light(self).await;
        }
    }

    pub fn set_docker_unreachable_for(&self, duration: Duration) {
        let mut tracker = self.health.lock().unwrap_or_else(|e| e.into_inner());
        tracker.docker_unreachable_since = Instant::now().checked_sub(duration);
    }

    pub fn health_snapshot(&self) -> WorkerHealth {
        let tracker = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let heartbeat = if self.ui_url.trim().is_empty() {
            Heartbeat::Unconfigured
        } else if ui_url_refused(&self.ui_url) {
            Heartbeat::Refused
        } else {
            Heartbeat::Configured {
                consecutive_failures: tracker.consecutive_heartbeat_failures,
                last_success_age_ms: tracker.last_heartbeat_ok.elapsed().as_millis() as u64,
                last_heartbeat: tracker.last_heartbeat.clone(),
                error: tracker.last_error,
            }
        };
        let outage_since = [tracker.docker_unreachable_since, tracker.guard_unread_since]
            .into_iter()
            .flatten()
            .min();
        let docker = match outage_since {
            Some(since) => HealthDocker::Unreachable {
                outage_ms: since.elapsed().as_millis() as u64,
                proxied: self.docker_proxied,
            },
            None => HealthDocker::Reachable,
        };
        WorkerHealth {
            worker: self.worker_name(),
            heartbeat,
            docker,
        }
    }

    pub fn worker_name(&self) -> String {
        self.auth
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .worker_name
            .clone()
    }

    pub fn worker_url(&self) -> String {
        self.auth
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .worker_url
            .clone()
    }

    /// Key used for inbound verification and identity digests: own key once enrolled,
    /// else shared fleet key. Never `enroll_token`.
    pub fn active_key(&self) -> Option<Secret> {
        let auth = self.auth.read().unwrap_or_else(|e| e.into_inner());
        auth.worker_key.clone().or_else(|| auth.fleet_key.clone())
    }

    /// Key presented on outbound heartbeats: own key, else enrollment token, else shared key.
    pub fn heartbeat_key(&self) -> Option<Secret> {
        let auth = self.auth.read().unwrap_or_else(|e| e.into_inner());
        auth.worker_key
            .clone()
            .or_else(|| self.enroll_token.clone())
            .or_else(|| auth.fleet_key.clone())
    }

    /// The file this worker waits for, while it has no key at all.
    pub fn awaited_key_file(&self) -> Option<&std::path::Path> {
        self.shared_key_file
            .as_deref()
            .filter(|_| self.heartbeat_key().is_none())
    }

    /// Take the shared key from the awaited file once the server has written it, and go on as
    /// after a normal start. Returns true when this call picked it up. The key is for joining
    /// only: calls from the server use the key it then issues. This worker never writes the file.
    pub fn pick_up_shared_key(&self) -> bool {
        use std::io::Write;
        let Some(path) = self.awaited_key_file() else {
            return false;
        };
        let key = match crate::read_shared_key(path) {
            Ok(Some(key)) => key,
            Ok(None) => return false,
            Err(error) => {
                if !self.shared_key_error_logged.swap(true, Ordering::AcqRel) {
                    let _ = writeln!(
                        std::io::stderr(),
                        "ERROR: The server's key in {} cannot be read ({error}). Fix the \
                         permissions of that file; this worker keeps trying.",
                        path.display()
                    );
                }
                return false;
            }
        };
        {
            let mut auth = self.auth.write().unwrap_or_else(|e| e.into_inner());
            if auth.worker_key.is_some() || auth.fleet_key.is_some() {
                return false;
            }
            auth.fleet_key = Some(key);
        }
        self.heartbeat_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .consecutive_auth_failures = 0;
        let _ = writeln!(
            std::io::stderr(),
            "INFO: Found the server's key in {}. Joining now.",
            path.display()
        );
        true
    }

    pub fn own_worker_key(&self) -> Option<Secret> {
        self.auth
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .worker_key
            .clone()
    }

    /// Own per-worker key only once confirmed (`!key_pending`).
    pub fn own_confirmed_worker_key(&self) -> Option<Secret> {
        let auth = self.auth.read().unwrap_or_else(|e| e.into_inner());
        if auth.key_pending {
            None
        } else {
            auth.worker_key.clone()
        }
    }

    pub fn is_key_pending(&self) -> bool {
        self.auth
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .key_pending
    }

    pub(crate) fn authenticate_headers(
        &self,
        headers: &axum::http::HeaderMap,
    ) -> Result<WorkerAuthKind, WorkerAuthError> {
        self.auth
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .authenticate(headers)
    }

    /// Persist a newly issued per-worker key atomically (`0600`) to `<data_dir>/.worker_key`
    /// and adopt it in memory with `key_pending = true`.
    ///
    /// Never adopts a key if this worker already holds one (returns `Ok(false)`), and never
    /// adopts a key in memory if persisting to disk fails (returns `Err`).
    pub fn adopt_worker_key(&self, key: &str) -> std::io::Result<bool> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let mut auth = self.auth.write().unwrap_or_else(|e| e.into_inner());
        if auth.worker_key.is_some() {
            return Ok(false);
        }
        let key_path = self.data_dir.join(".worker_key");
        heartbeat::write_secret_file_atomic(&key_path, trimmed)?;
        // This worker's own write: without a new seal, the next start takes it for an older
        // worker's change and replaces the `pre-4.1.0` snapshot with one that has this key.
        cashpilot_store_worker::reseal_existing(&self.data_dir);
        auth.worker_key = Some(Secret::new(trimmed));
        auth.key_pending = true;
        Ok(true)
    }

    /// Complete the enrolment handover once the UI accepts a heartbeat signed with our own key.
    pub fn confirm_worker_key(&self, sent_key: &str) {
        let mut auth = self.auth.write().unwrap_or_else(|e| e.into_inner());
        if let Some(ref wk) = auth.worker_key
            && ct_eq_secret(wk.expose(), sent_key)
        {
            auth.key_pending = false;
        }
    }

    /// Forget this worker's per-worker key after sustained 401 rejection so the next heartbeat
    /// re-enrols. Keeps the in-memory key untouched if the file on disk cannot be removed.
    pub fn discard_worker_key(&self, reason: &str) -> bool {
        let key_path = self.data_dir.join(".worker_key");
        match std::fs::remove_file(&key_path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr(),
                    "ERROR: Could not remove the stale per-worker key at {}: {err}. Delete it by \
                     hand and restart this container to re-enrol.",
                    key_path.display()
                );
                return false;
            }
        }
        cashpilot_store_worker::reseal_existing(&self.data_dir);
        let mut auth = self.auth.write().unwrap_or_else(|e| e.into_inner());
        auth.worker_key = None;
        auth.key_pending = false;
        let fallback = if self.enroll_token.is_some() {
            "enrollment token"
        } else {
            "shared key"
        };
        {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "WARNING: Discarded this worker's per-worker key ({reason}). Re-enrolling with the \
                 {fallback} on the next heartbeat."
            );
        }
        true
    }

    /// `lan_fence.refresh_outside`: recount the earners outside the fence after a deploy or a
    /// removal. Legacy mode counts the earners on Docker's default bridge; `on` and `operator`
    /// count those outside the fence's network; with no mode (off, or never resolved) nothing
    /// is recounted. Never fails the caller.
    pub async fn refresh_outside_earners(&self) {
        let (mode, network) = {
            let iso = self.isolation.lock().unwrap_or_else(|e| e.into_inner());
            (iso.mode.clone(), iso.network.clone())
        };
        let target = match (mode.as_deref(), network) {
            (Some("legacy"), _) => None,
            (Some("on" | "operator"), Some(net)) if !net.is_empty() => Some(net),
            _ => return,
        };
        let filters = json!({ "label": [format!("{MANAGED_LABEL}=true")] });
        let res = self
            .docker
            .list_containers_with_filters(true, Some(&filters))
            .await;
        self.record_docker_result(&res);
        let Ok(mut containers) = res else {
            return;
        };
        containers.retain(|c| !crate::desktops::is_browser(c));
        let outside: Vec<Value> = match target {
            Some(net) => containers
                .into_iter()
                .filter(|c| outside_network(c, &net))
                .collect(),
            None => containers.into_iter().filter(on_default_bridge).collect(),
        };
        let (running, restarting, stopped) = split_by_state(&outside);
        let mut iso = self.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.earners_outside = running;
        iso.earners_outside_restarting = restarting;
        iso.earners_outside_stopped = stopped;
    }

    pub fn try_acquire_isolation_check(&self) -> bool {
        self.isolation_check_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn release_isolation_check(&self) {
        self.isolation_check_busy.store(false, Ordering::Release);
    }

    pub fn try_acquire_gvisor_check(&self) -> bool {
        self.gvisor_check_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn release_gvisor_check(&self) {
        self.gvisor_check_busy.store(false, Ordering::Release);
    }

    pub fn try_acquire_self_update(&self) -> bool {
        self.self_update_busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn release_self_update(&self) {
        self.self_update_busy.store(false, Ordering::Release);
    }
}

fn networks_of(c: &Value) -> BTreeSet<&str> {
    c.get("NetworkSettings")
        .and_then(|ns| ns.get("Networks"))
        .and_then(Value::as_object)
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

/// `lan_fence._outside_containers`: a managed container counts as outside `network` unless it
/// is on that network alone and was created for it. Host, none and `container:` modes have no
/// network of their own and are skipped.
fn outside_network(c: &Value, network: &str) -> bool {
    let mode = c
        .pointer("/HostConfig/NetworkMode")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("bridge");
    if matches!(mode, "host" | "none") || mode.starts_with("container:") {
        return false;
    }
    let nets = networks_of(c);
    !(nets.len() == 1 && nets.contains(network) && mode == network)
}

/// `lan_fence._on_default_bridge`.
fn on_default_bridge(c: &Value) -> bool {
    let mode = c
        .pointer("/HostConfig/NetworkMode")
        .and_then(Value::as_str)
        .unwrap_or("");
    matches!(mode, "bridge" | "default") || networks_of(c).contains("bridge")
}

/// `lan_fence._set_outside`: running, restarting and stopped earners apart (#1414), each
/// named by its service label or its container name, running > restarting > stopped.
fn split_by_state(containers: &[Value]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut running = BTreeSet::new();
    let mut restarting = BTreeSet::new();
    let mut stopped = BTreeSet::new();
    for c in containers {
        let name = labels(c)
            .and_then(|m| m.get(LABEL_SERVICE))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| name_of(c));
        match c.get("State").and_then(Value::as_str).unwrap_or_default() {
            "running" => running.insert(name),
            "restarting" => restarting.insert(name),
            // `paused`, `exited`, `created`, `dead` all count as stopped.
            _ => stopped.insert(name),
        };
    }
    restarting.retain(|n| !running.contains(n));
    stopped.retain(|n| !running.contains(n) && !restarting.contains(n));
    (
        running.into_iter().collect(),
        restarting.into_iter().collect(),
        stopped.into_iter().collect(),
    )
}

/// Classify CashPilot-managed containers outside `target_network` into
/// `(earners_outside, earners_outside_restarting, earners_outside_stopped)`,
/// matching `lan_fence._outside_containers` + `_set_outside` (#1414: `paused` counts as
/// stopped; running > restarting > stopped). A browser is no earner.
pub fn classify_outside_earners(
    containers: &[Value],
    target_network: &str,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let outside: Vec<Value> = containers
        .iter()
        .filter(|c| !crate::desktops::is_browser(c) && outside_network(c, target_network))
        .cloned()
        .collect();
    split_by_state(&outside)
}

/// Whether `CASHPILOT_UI_URL` is refused (`app/worker_api.py:_ui_url_refusal`): `true` unless
/// `app/cleartext.py:bearer_allowed` lets a bearer key travel to it, which is https anywhere and
/// plain http only to a private host. An IP literal is judged as an address before a
/// single-label name is let through.
pub fn ui_url_refused(raw: &str) -> bool {
    !cashpilot_enrollment_api::cleartext::bearer_allowed(raw)
}

#[cfg(test)]
mod shutdown_cleanup_tests {
    use super::*;
    use crate::WorkerAuthConfig;
    use cashpilot_worker_runtime::DockerEndpoint;

    #[tokio::test]
    async fn drain_cleanup_tasks_bounds_wait_and_names_stuck_container() {
        let state = Arc::new(WorkerState::new(
            WorkerAuthConfig {
                worker_key: None,
                fleet_key: None,
                key_pending: false,
                worker_name: String::new(),
                worker_url: String::new(),
            },
            DockerClient::new(DockerEndpoint::Tcp {
                host: "127.0.0.1".to_owned(),
                port: 1,
            }),
        ));
        let guard = state.register_cleanup_task("mysterium");
        guard.set_container_name("cashpilot-mysterium");

        let stuck = state.drain_cleanup_tasks(Duration::from_millis(50)).await;
        assert_eq!(stuck, vec!["cashpilot-mysterium".to_owned()]);

        drop(guard);
        let after = state.drain_cleanup_tasks(Duration::from_millis(50)).await;
        assert!(after.is_empty());
    }

    #[test]
    fn request_shutdown_persists_when_no_receiver_is_subscribed() {
        let state = WorkerState::new(
            WorkerAuthConfig {
                worker_key: None,
                fleet_key: None,
                key_pending: false,
                worker_name: String::new(),
                worker_url: String::new(),
            },
            DockerClient::new(DockerEndpoint::Tcp {
                host: "127.0.0.1".to_owned(),
                port: 1,
            }),
        );
        assert!(!state.is_shutting_down());
        state.request_shutdown();
        assert!(
            state.is_shutting_down(),
            "shutdown flag must be stored even when no receiver is subscribed"
        );
        let rx = state.shutdown_rx();
        assert!(
            *rx.borrow(),
            "receivers subscribed after shutdown must observe the latched shutdown state"
        );
    }

    /// An enrolment is this worker's own write. If the next start took it for an older worker's,
    /// a rollback to 4.0.x would bring back the new key instead of the one 4.0.x had.
    #[test]
    fn a_new_worker_key_keeps_the_rollback_snapshot() {
        use cashpilot_store_worker::WorkerStore;

        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(".worker_key");
        std::fs::write(&key_file, "key-4.0").unwrap();
        drop(WorkerStore::open(dir.path(), "box", false).unwrap());
        let snapshot = dir.path().join("backups/pre-4.1.0/.worker_key");

        let mut state = WorkerState::new(
            WorkerAuthConfig {
                worker_key: Some(Secret::new("key-4.0")),
                fleet_key: Some(Secret::new("fleet")),
                key_pending: false,
                worker_name: String::new(),
                worker_url: String::new(),
            },
            DockerClient::new(DockerEndpoint::Tcp {
                host: "127.0.0.1".to_owned(),
                port: 1,
            }),
        );
        state.data_dir = dir.path().to_path_buf();

        assert!(state.discard_worker_key("test"));
        assert!(!key_file.exists());
        drop(WorkerStore::open(dir.path(), "box", false).unwrap());
        assert_eq!(std::fs::read_to_string(&snapshot).unwrap(), "key-4.0");

        assert!(state.adopt_worker_key("key-new").unwrap());
        drop(WorkerStore::open(dir.path(), "box", false).unwrap());
        assert_eq!(std::fs::read_to_string(&snapshot).unwrap(), "key-4.0");
    }
}

#[cfg(test)]
mod outside_tests {
    use super::*;

    /// A change of the network can leave a browser behind, and a browser is no earner.
    #[test]
    fn a_browser_is_no_earner_outside_the_fence() {
        let left = |name: &str, label: &str| {
            json!({
                "Names": [format!("/{name}")],
                "State": "exited",
                "Labels": {"cashpilot.managed": "true", label: "default"},
                "HostConfig": {"NetworkMode": "cashpilot-isolated"},
                "NetworkSettings": {"Networks": {"cashpilot-isolated": {}}},
            })
        };
        let containers = [
            left("cashpilot-browser-default", "cashpilot.browser"),
            left("cashpilot-honeygain", "cashpilot.service"),
        ];
        let (running, restarting, stopped) = classify_outside_earners(&containers, "my-net");
        assert!(running.is_empty() && restarting.is_empty());
        assert_eq!(stopped, ["default"], "the earner, by its service label");
    }
}
