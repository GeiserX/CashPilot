//! Shared live runtime state for the authenticated 8081 worker HTTP listener.

use std::{
    collections::{BTreeSet, HashMap},
    net::IpAddr,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use cashpilot_health::{Docker as HealthDocker, Heartbeat, HeartbeatError, Worker as WorkerHealth};
use cashpilot_worker_runtime::{
    DEFAULT_DOCKER_HOST, DockerClient, DockerEndpoint, DockerError, MANAGED_LABEL, PROXY_SOCKET_DIR,
};
use serde_json::{Value, json};
use url::Url;

use crate::{WorkerAuthConfig, step_up::NonceReplayStore};

pub const LABEL_SERVICE: &str = "cashpilot.service";
pub const LABEL_DEPLOYED_BY: &str = "cashpilot.deployed-by";
pub const LABEL_CATEGORY: &str = "cashpilot.category";
pub const LABEL_INSTANCE: &str = "cashpilot.instance";
pub const LABEL_PROXIED: &str = "cashpilot.proxied";
pub const LABEL_PROXY_ID: &str = "cashpilot.proxy-id";
pub const ISOLATION_NETWORK: &str = "cashpilot-isolated";
pub const MAX_INSTANCES: i64 = 10;

/// Live health observation state (never calls Docker on `GET /api/health`, matching
/// `app/worker_api.py:4183-4186`).
#[derive(Debug, Clone)]
pub struct HealthTracker {
    pub docker_unreachable_since: Option<Instant>,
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
            Ok(_) | Err(DockerError::NotFound(_) | DockerError::Api { .. }) => {
                tracker.docker_unreachable_since = None;
            }
            Err(
                DockerError::Connect(_)
                | DockerError::Timeout
                | DockerError::Protocol(_)
                | DockerError::InvalidEndpoint(_)
                | DockerError::ResponseTooLarge { .. },
            ) => {
                tracker
                    .docker_unreachable_since
                    .get_or_insert_with(Instant::now);
            }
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

    /// Recompute `earners_outside`, `earners_outside_restarting`, and `earners_outside_stopped`
    /// from the live Docker daemon, matching `app/lan_fence.py:1700-1740` (item 10 / #1414).
    pub async fn refresh_outside_earners(&self, target_network: &str) -> Result<(), DockerError> {
        let filters = json!({ "label": [format!("{MANAGED_LABEL}=true")] });
        let res = self
            .docker
            .list_containers_with_filters(true, Some(&filters))
            .await;
        self.record_docker_result(&res);
        let containers = res?;
        let (running, restarting, stopped) = classify_outside_earners(&containers, target_network);
        let mut iso = self.isolation.lock().unwrap_or_else(|e| e.into_inner());
        iso.earners_outside = running;
        iso.earners_outside_restarting = restarting;
        iso.earners_outside_stopped = stopped;
        Ok(())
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

/// Classify CashPilot-managed containers outside `target_network` into
/// `(earners_outside, earners_outside_restarting, earners_outside_stopped)`
/// matching `app/lan_fence.py:1700-1740` and #1414 (`paused` counts as stopped;
/// running > restarting > stopped deduplication).
pub fn classify_outside_earners(
    containers: &[Value],
    target_network: &str,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut running = BTreeSet::new();
    let mut restarting = BTreeSet::new();
    let mut stopped = BTreeSet::new();

    for c in containers {
        let labels = c.get("Labels").and_then(Value::as_object);
        if labels
            .and_then(|m| m.get(LABEL_PROXIED))
            .and_then(Value::as_str)
            == Some("true")
        {
            continue;
        }
        let host_net_mode = c
            .get("HostConfig")
            .and_then(|h| h.get("NetworkMode"))
            .and_then(Value::as_str)
            .unwrap_or("default");
        if matches!(host_net_mode, "host" | "none") || host_net_mode.starts_with("container:") {
            continue;
        }
        let nets: BTreeSet<&str> = c
            .get("NetworkSettings")
            .and_then(|ns| ns.get("Networks"))
            .and_then(Value::as_object)
            .map(|m| m.keys().map(String::as_str).collect())
            .unwrap_or_default();

        let on_target_only =
            nets.len() == 1 && nets.contains(target_network) && host_net_mode == target_network;
        if on_target_only {
            continue;
        }

        let name = labels
            .and_then(|m| m.get(LABEL_SERVICE))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                c.get("Names")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .map(|s| s.trim_start_matches('/').to_owned())
            })
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }

        let state = c.get("State").and_then(Value::as_str).unwrap_or_default();
        if state.eq_ignore_ascii_case("running") {
            running.insert(name);
        } else if state.eq_ignore_ascii_case("restarting") {
            restarting.insert(name);
        } else {
            // `paused`, `exited`, `created`, `dead` all count as stopped (Python never pauses earners).
            stopped.insert(name);
        }
    }

    restarting.retain(|n| !running.contains(n));
    stopped.retain(|n| !running.contains(n) && !restarting.contains(n));

    (
        running.into_iter().collect(),
        restarting.into_iter().collect(),
        stopped.into_iter().collect(),
    )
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
