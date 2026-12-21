//! Shared live runtime state for the authenticated 8081 worker HTTP listener.

use std::{
    collections::{BTreeSet, HashMap},
    net::IpAddr,
    path::PathBuf,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use cashpilot_catalog::Catalog;

use cashpilot_health::{Docker as HealthDocker, Heartbeat, HeartbeatError, Worker as WorkerHealth};
use cashpilot_worker_api::observations::Resume;
use cashpilot_worker_runtime::{
    DEFAULT_DOCKER_HOST, DockerClient, DockerEndpoint, DockerError, MANAGED_LABEL,
    PROXY_POLICY_DIGEST_PATH, PROXY_SOCKET_DIR,
};
use serde_json::{Value, json};
use url::Url;

use crate::{
    WorkerAuthConfig,
    guards::{SlugWork, labels, name_of},
    step_up::NonceReplayStore,
};

pub use crate::guards::{LABEL_INSTANCE, LABEL_PROXY, LABEL_ROLE, LABEL_SERVICE};
pub const LABEL_DEPLOYED_BY: &str = "cashpilot.deployed-by";
pub const LABEL_CATEGORY: &str = "cashpilot.category";
pub const ISOLATION_NETWORK: &str = "cashpilot-isolated";
pub const MAX_INSTANCES: i64 = 10;

/// Live health observation state (never calls Docker on `GET /api/health`, matching
/// `app/worker_api.py:4183-4186`).
#[derive(Debug, Clone)]
pub struct HealthTracker {
    pub docker_unreachable_since: Option<Instant>,
    /// A container listing failed (`orchestrator._docker_listing_failed`): only a listing that
    /// works ends the outage, never a ping or another call Docker answers.
    pub docker_listing_failed: bool,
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
            docker_listing_failed: false,
            ui_connected: false,
            last_heartbeat: "never".to_owned(),
            last_heartbeat_ok: Instant::now(),
            consecutive_heartbeat_failures: 0,
            last_error: None,
            last_error_text: String::new(),
        }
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
}

/// Shared state injected into the live 8081 worker Axum router.
pub struct WorkerState {
    pub auth: WorkerAuthConfig,
    pub docker: DockerClient,
    pub client_id: String,
    pub data_dir: PathBuf,
    pub ui_url: String,
    pub proxied_only: bool,
    pub container_runtime: Option<String>,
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
    pub copy_deploys: Mutex<HashMap<(String, i64), usize>>,
    pub copy_starts: Mutex<HashMap<(String, i64), usize>>,
    pub copy_removals: Mutex<HashMap<(String, i64), usize>>,
    pub isolation_check_busy: AtomicBool,
    pub gvisor_check_busy: AtomicBool,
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
    /// Where the socket proxy writes its policy digest (`CP_PROXY_DIGEST_PATH`).
    pub proxy_digest_path: PathBuf,
    pub slug_work: Mutex<SlugWork>,
    pub route_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// `orchestrator.GATED_DEPLOY_LOCK`.
    pub gated_lock: tokio::sync::Mutex<()>,
    /// Where the next health-probe batch starts (`health_probe._resume*`).
    pub probe_resume: tokio::sync::Mutex<Resume>,
    /// The health probe's reads in flight (`health_probe._slots`).
    pub probe_slots: Arc<tokio::sync::Semaphore>,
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
        let _ =
            ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut proxy_start_key);
        Self {
            auth,
            docker,
            client_id,
            data_dir: PathBuf::from("/data"),
            ui_url: String::new(),
            proxied_only: false,
            container_runtime: None,
            container_network: None,
            helper_image: None,
            container_dns: Ok(None),
            isolation_env: "auto".to_owned(),
            secure_vm_of: None,
            secure_vm_ask_dir: PathBuf::from("/run/cashpilot-vm-ask"),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            docker_proxied,
            health: Mutex::new(HealthTracker::default()),
            isolation: Mutex::new(IsolationState::default()),
            copy_deploys: Mutex::new(HashMap::new()),
            copy_starts: Mutex::new(HashMap::new()),
            copy_removals: Mutex::new(HashMap::new()),
            isolation_check_busy: AtomicBool::new(false),
            gvisor_check_busy: AtomicBool::new(false),
            step_up_nonces: NonceReplayStore::default(),
            proxy_start_key,
            catalog: bundled_catalog(),
            hostname: own_hostname(),
            upgrade_mode: None,
            raw_socket: PathBuf::from("/var/run/docker.sock"),
            proxy_digest_path: PathBuf::from(PROXY_POLICY_DIGEST_PATH),
            slug_work: Mutex::new(SlugWork::default()),
            route_locks: Mutex::new(HashMap::new()),
            gated_lock: tokio::sync::Mutex::new(()),
            probe_resume: tokio::sync::Mutex::new(Resume::default()),
            probe_slots: Arc::new(tokio::sync::Semaphore::new(4)),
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
                // `_mark_docker_available`: an answer does not end a listing outage.
                if !tracker.docker_listing_failed {
                    tracker.docker_unreachable_since = None;
                }
            }
            Err(
                DockerError::Connect(_)
                | DockerError::Timeout
                | DockerError::Protocol(_)
                | DockerError::InvalidEndpoint(_),
            ) => {
                tracker
                    .docker_unreachable_since
                    .get_or_insert_with(Instant::now);
            }
        }
    }

    /// The outcome of a container listing (`_mark_listing_failed` / `_mark_docker_listed`).
    /// Any failure, an error status included, is an outage that only a listing that works ends:
    /// a daemon that answers the ping but cannot list its containers manages nothing.
    pub fn record_listing_result<T>(&self, res: &Result<T, DockerError>) {
        let mut tracker = self.health.lock().unwrap_or_else(|e| e.into_inner());
        if res.is_ok() {
            tracker.docker_listing_failed = false;
            tracker.docker_unreachable_since = None;
        } else {
            tracker.docker_listing_failed = true;
            tracker
                .docker_unreachable_since
                .get_or_insert_with(Instant::now);
        }
    }

    /// One look at Docker, as 3.x's start, wait-for-Docker, guard and fence loops take it, so
    /// `/api/health` sees an outage even when nothing else calls Docker: a ping, then, while a
    /// listing outage is open, the listing again (`_recheck_status_listing`).
    pub async fn observe_docker(&self) {
        let ping = self.docker.ping().await;
        self.record_docker_result(&ping);
        let listing_failed = self
            .health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .docker_listing_failed;
        if listing_failed {
            let _ = crate::read_routes::list_managed_containers(self).await;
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
        } else if is_cleartext_public_url(&self.ui_url) {
            Heartbeat::Refused
        } else {
            Heartbeat::Configured {
                consecutive_failures: tracker.consecutive_heartbeat_failures,
                last_success_age_ms: tracker.last_heartbeat_ok.elapsed().as_millis() as u64,
                last_heartbeat: tracker.last_heartbeat.clone(),
                error: tracker.last_error,
            }
        };
        let docker = match tracker.docker_unreachable_since {
            Some(since) => HealthDocker::Unreachable {
                outage_ms: since.elapsed().as_millis() as u64,
                proxied: self.docker_proxied,
            },
            None => HealthDocker::Reachable,
        };
        WorkerHealth {
            worker: self.auth.worker_name.clone(),
            heartbeat,
            docker,
        }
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
        let Ok(containers) = res else {
            return;
        };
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
/// stopped; running > restarting > stopped).
pub fn classify_outside_earners(
    containers: &[Value],
    target_network: &str,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let outside: Vec<Value> = containers
        .iter()
        .filter(|c| outside_network(c, target_network))
        .cloned()
        .collect();
    split_by_state(&outside)
}

/// Returns true iff `raw` is a plain `http://` URL pointing to a public (non-private) host,
/// matching `app/cleartext.py` and `app/worker_api.py:_ui_url_refusal`.
pub fn is_cleartext_public_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else {
        return false;
    };
    if !url.scheme().eq_ignore_ascii_case("http") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower == "localhost" || !host_lower.contains('.') {
        return false;
    }
    if [".local", ".lan", ".home.arpa", ".internal", ".ts.net"]
        .iter()
        .any(|suffix| host_lower.ends_with(suffix))
    {
        return false;
    }
    let stripped = host_lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host_lower);
    if let Ok(ip) = stripped.parse::<IpAddr>() {
        return !is_private_ip(ip);
    }
    true
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
        }
    }
}
