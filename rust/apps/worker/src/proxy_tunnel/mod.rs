//! Proxied copies of a service: earners that can only leave through a proxy
//! (`app/proxy_tunnel.py`).

pub mod gate;
pub mod legacy;
pub mod markers;
pub mod move_engine;
pub mod ops;
pub mod own_address;
pub mod recovery;
pub mod sidecar;
pub mod status;
pub mod tunnel_mgr;
pub mod watchdog;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cashpilot_tunnel_spec::{redact, wireguard::VpnConfigError};
use cashpilot_worker_runtime::DockerError;
use serde_json::{Value, json};

use crate::{
    deploy::proxy_refusal,
    guards::{detail, py_repr},
    i18n::t,
};

pub const READY_TIMEOUT: Duration = Duration::from_secs(45);
/// Longer than the 5 s `tunnel/cp-tunnel` gives `tailscale logout`: a tunnel killed before it
/// logged out leaves its device in the tailnet. The server counts on the same value.
pub const SIDECAR_STOP_SECONDS: u64 = 10;
pub const STAGED_SUFFIX: &str = "-next";
pub const MOVING_SUFFIX: &str = "-moving";
pub const RETIRED_SUFFIX: &str = ".old";
pub const STAGED_STALE_SECONDS: u64 = 300;
pub const REPLACE_PULL_SECONDS: u64 = 60;
pub const DOWNGRADE_START_SECONDS: u64 = 120;
pub const STATUS_SWAP_WAIT: Duration = Duration::from_secs(20);
pub const UNREAD_TRIP_PASSES: usize = 3;
pub const TRIP_EXIT: i64 = 86;

/// Failure record for an obsolete-tunnel replacement attempt.
#[derive(Debug, Clone)]
pub struct ReplacementFailure {
    pub attempted_at: Instant,
    pub source_id: String,
    pub reason: String,
    pub reason_wire: Option<Value>,
}

/// Runtime state owned by the proxied-copy subsystem on `WorkerState`.
///
/// Canonical lock order is documented once beside `WorkerState::gated_lock` in `state.rs`.
/// - `status_with_inventory` holds `swap_lock` across the scan and calls `finish_stale_staged`
///   without re-acquiring `swap_lock` (taking `proxy_lock` only via non-blocking `try_lock`).
/// - `held_lock`, `deploy_locks`, and gate state maps (`failed_gates`, `pending_gate_stops`)
///   are leaf synchronous mutexes never held across `.await`.
pub struct ProxyTunnelState {
    pub deploy_locks: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    pub swap_lock: tokio::sync::Mutex<()>,
    pub held_lock: Mutex<()>,
    pub trips_unrecorded: Mutex<BTreeSet<String>>,
    pub no_folder_flush_logged: Mutex<BTreeSet<String>>,
    pub failed_gates: Mutex<HashMap<String, String>>,
    pub pending_gate_stops: Mutex<HashMap<String, Option<String>>>,
    pub unread_trip_passes: Mutex<HashMap<String, usize>>,
    /// Tunnels whose `/run/tripped` the socket proxy refused to show at the last read.
    pub trip_reads_refused: Mutex<BTreeSet<String>>,
    pub replace_failed: Mutex<HashMap<String, ReplacementFailure>>,
    pub replace_waiting: Mutex<HashMap<String, String>>,
    pub replacing: Arc<tokio::sync::Mutex<()>>,
    pub downgrade: Mutex<Option<(Instant, bool)>>,
    pub ready_timeout: Duration,
    pub ready_poll_interval: Duration,
    pub replace_pull_timeout: Duration,
    /// Time between two checks of the running tunnels against this box's current public
    /// address (`CASHPILOT_OWN_IP_CHECK_SECONDS`).
    pub own_ip_check_interval: Duration,
    /// How long one of those checks waits for a tunnel to report its exit.
    pub own_ip_probe_timeout: Duration,
    pub staged_stale_seconds: u64,
    pub tunnel_image_override: Option<String>,
    pub resolver_override: Mutex<Option<HashMap<String, Result<String, String>>>>,
    pub egress_ip_override: Mutex<Option<Option<String>>>,
    pub folder_sync_error: Mutex<Option<String>>,
    /// Process start time, used to avoid sweeping in-flight proxy test tunnels on Docker reconnect.
    pub started_at: Instant,
}

impl Default for ProxyTunnelState {
    fn default() -> Self {
        Self {
            deploy_locks: Mutex::new(HashMap::new()),
            swap_lock: tokio::sync::Mutex::new(()),
            held_lock: Mutex::new(()),
            trips_unrecorded: Mutex::new(BTreeSet::new()),
            no_folder_flush_logged: Mutex::new(BTreeSet::new()),
            failed_gates: Mutex::new(HashMap::new()),
            pending_gate_stops: Mutex::new(HashMap::new()),
            unread_trip_passes: Mutex::new(HashMap::new()),
            trip_reads_refused: Mutex::new(BTreeSet::new()),
            replace_failed: Mutex::new(HashMap::new()),
            replace_waiting: Mutex::new(HashMap::new()),
            replacing: Arc::new(tokio::sync::Mutex::new(())),
            downgrade: Mutex::new(None),
            ready_timeout: READY_TIMEOUT,
            ready_poll_interval: Duration::from_secs(1),
            replace_pull_timeout: Duration::from_secs(REPLACE_PULL_SECONDS),
            own_ip_check_interval: Duration::from_secs(
                cashpilot_config::OWN_IP_CHECK_DEFAULT_SECONDS,
            ),
            own_ip_probe_timeout: own_address::PROBE_TIMEOUT,
            staged_stale_seconds: STAGED_STALE_SECONDS,
            tunnel_image_override: std::env::var("CASHPILOT_TUNNEL_IMAGE")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            resolver_override: Mutex::new(None),
            egress_ip_override: Mutex::new(None),
            folder_sync_error: Mutex::new(None),
            started_at: Instant::now(),
        }
    }
}

impl ProxyTunnelState {
    /// Per-proxy operation lock (`proxy_tunnel._deploy_lock`).
    pub fn proxy_lock(&self, proxy_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.deploy_locks.lock().unwrap_or_else(|e| e.into_inner());
        locks
            .entry(proxy_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

/// Errors raised by `proxy_tunnel` operations, mapped to 3.x HTTP status and JSON detail.
#[derive(Debug)]
pub enum ProxyError {
    Tunnel { status: StatusCode, message: String },
    RecordNotFlushed { message: String },
    RecoveryConflict { message: String },
    TunnelTripped { message: String },
    CopyNotRunning { message: String },
    NotFound { message: String },
    DeployTargetChanged { actual: String, message: String },
    StartTargetsChanged { targets: BTreeMap<String, String> },
    TunnelPullTimeout { image: String, minutes: u64 },
    WorkerShuttingDown,
    Docker(DockerError),
    NotImplementedYet { message: String },
}

impl ProxyError {
    pub fn tunnel(message: impl Into<String>) -> Self {
        Self::Tunnel {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    pub fn tunnel_status(status: StatusCode, message: impl Into<String>) -> Self {
        Self::Tunnel {
            status,
            message: message.into(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Tunnel { message, .. }
            | Self::RecordNotFlushed { message }
            | Self::RecoveryConflict { message }
            | Self::TunnelTripped { message }
            | Self::CopyNotRunning { message }
            | Self::NotFound { message }
            | Self::DeployTargetChanged { message, .. }
            | Self::NotImplementedYet { message } => message.clone(),
            Self::StartTargetsChanged { .. } => {
                "Starting this copy requires replacing the listed containers in its shared tunnel."
                    .to_owned()
            }
            Self::TunnelPullTimeout { image, minutes } => t(
                "err.orchestrator.deploy_past_deadline",
                json!({"image": image, "minutes": minutes}),
            ),
            Self::WorkerShuttingDown => "Worker is shutting down.".to_owned(),
            Self::Docker(err) => err.to_string(),
        }
    }

    pub fn redact_with(self, secrets: &[String]) -> Self {
        if secrets.is_empty() {
            return self;
        }
        match self {
            Self::Tunnel { status, message } => Self::Tunnel {
                status,
                message: redact::redact(&message, secrets),
            },
            Self::RecordNotFlushed { message } => Self::RecordNotFlushed {
                message: redact::redact(&message, secrets),
            },
            Self::RecoveryConflict { message } => Self::RecoveryConflict {
                message: redact::redact(&message, secrets),
            },
            Self::TunnelTripped { message } => Self::TunnelTripped {
                message: redact::redact(&message, secrets),
            },
            Self::CopyNotRunning { message } => Self::CopyNotRunning {
                message: redact::redact(&message, secrets),
            },
            Self::NotFound { message } => Self::NotFound {
                message: redact::redact(&message, secrets),
            },
            Self::DeployTargetChanged { actual, message } => Self::DeployTargetChanged {
                actual,
                message: redact::redact(&message, secrets),
            },
            Self::StartTargetsChanged { targets } => Self::StartTargetsChanged { targets },
            Self::TunnelPullTimeout { image, minutes } => {
                Self::TunnelPullTimeout { image, minutes }
            }
            Self::WorkerShuttingDown => Self::WorkerShuttingDown,
            Self::Docker(err) => {
                let (status, message) = match &err {
                    DockerError::Api { .. } => {
                        if let Some(refusal) = proxy_refusal(&err) {
                            (StatusCode::FORBIDDEN, redact::redact(&refusal, secrets))
                        } else {
                            (
                                StatusCode::CONFLICT,
                                redact::redact(&err.to_string(), secrets),
                            )
                        }
                    }
                    DockerError::NotFound(_) => (
                        StatusCode::CONFLICT,
                        redact::redact(&err.to_string(), secrets),
                    ),
                    DockerError::Timeout => (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        t("worker.proxied_copy_operation_failed", json!({})),
                    ),
                    DockerError::Connect(_)
                    | DockerError::Protocol(_)
                    | DockerError::InvalidEndpoint(_)
                    | DockerError::ResponseTooLarge { .. } => (
                        StatusCode::SERVICE_UNAVAILABLE,
                        redact::redact(&err.to_string(), secrets),
                    ),
                };
                Self::Tunnel { status, message }
            }
            Self::NotImplementedYet { message } => Self::NotImplementedYet { message },
        }
    }

    /// Map a `ProxyError` to an Axum `Response` matching `worker_api._proxy_http_error`.
    pub fn into_response(self, secrets: &[String], report_stopped: bool) -> Response {
        match self {
            Self::DeployTargetChanged { actual, message } => detail(
                StatusCode::CONFLICT,
                json!({
                    "error": "deploy_target_changed",
                    "message": redact::redact(&message, secrets),
                    "current_container": actual,
                }),
            ),
            Self::RecoveryConflict { message } => detail(
                StatusCode::CONFLICT,
                json!({
                    "error": "proxy_recovery_conflict",
                    "message": redact::redact(&message, secrets),
                }),
            ),
            Self::TunnelTripped { message } => detail(
                StatusCode::CONFLICT,
                json!({
                    "error": "tunnel_tripped",
                    "message": redact::redact(&message, secrets),
                }),
            ),
            Self::CopyNotRunning { message } => {
                let msg = redact::redact(&message, secrets);
                if report_stopped {
                    detail(
                        StatusCode::CONFLICT,
                        json!({"error": "proxied_copy_stopped", "message": msg}),
                    )
                } else {
                    detail(StatusCode::CONFLICT, msg)
                }
            }
            Self::Tunnel { status, message } => {
                detail(status, redact::redact(&message, secrets))
            }
            Self::RecordNotFlushed { message } => {
                detail(StatusCode::CONFLICT, redact::redact(&message, secrets))
            }
            Self::NotFound { message } => {
                detail(StatusCode::NOT_FOUND, redact::redact(&message, secrets))
            }
            Self::StartTargetsChanged { targets } => (
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": {
                        "error": "confirm_proxy_start_targets",
                        "message": "Starting this copy requires replacing the listed containers in its shared tunnel.",
                        "expected_containers": targets,
                    }
                })),
            )
                .into_response(),
            Self::TunnelPullTimeout { image, minutes } => detail(
                StatusCode::CONFLICT,
                t(
                    "err.orchestrator.deploy_past_deadline",
                    json!({"image": image, "minutes": minutes}),
                ),
            ),
            Self::WorkerShuttingDown => {
                detail(StatusCode::SERVICE_UNAVAILABLE, "Worker is shutting down.")
            }
            Self::NotImplementedYet { message } => crate::guards::not_ported(message),
            Self::Docker(err) => docker_error_to_response(&err, secrets),
        }
    }
}

impl From<std::io::Error> for ProxyError {
    fn from(err: std::io::Error) -> Self {
        Self::tunnel(err.to_string())
    }
}

impl From<DockerError> for ProxyError {
    fn from(err: DockerError) -> Self {
        Self::Docker(err)
    }
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

pub fn docker_error_to_response(err: &DockerError, secrets: &[String]) -> Response {
    match err {
        DockerError::Api { .. } => {
            if let Some(refusal) = proxy_refusal(err) {
                return detail(StatusCode::FORBIDDEN, redact::redact(&refusal, secrets));
            }
            let raw = match err {
                DockerError::Api { message, .. } => message.as_str(),
                _ => "",
            };
            let cleaned: String = redact::redact(raw, secrets)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(300)
                .collect();
            detail(
                StatusCode::CONFLICT,
                t(
                    "worker.docker_refused_container",
                    json!({"reason": cleaned}),
                ),
            )
        }
        DockerError::NotFound(what) => detail(
            StatusCode::CONFLICT,
            t(
                "worker.docker_refused_container",
                json!({"reason": redact::redact(what, secrets)}),
            ),
        ),
        DockerError::Timeout => detail(
            StatusCode::INTERNAL_SERVER_ERROR,
            t("worker.proxied_copy_operation_failed", json!({})),
        ),
        DockerError::Connect(_)
        | DockerError::Protocol(_)
        | DockerError::InvalidEndpoint(_)
        | DockerError::ResponseTooLarge { .. } => detail(
            StatusCode::SERVICE_UNAVAILABLE,
            redact::redact(&err.to_string(), secrets),
        ),
    }
}

/// Translate a `cashpilot_tunnel_spec::TunnelImageError` using the active request locale.
pub fn translate_tunnel_image_err(err: cashpilot_tunnel_spec::TunnelImageError) -> ProxyError {
    match err {
        cashpilot_tunnel_spec::TunnelImageError::FloatingOverride(raw) => ProxyError::tunnel(t(
            "err.proxy_tunnel.cashpilot_tunnel_image_give_exact",
            json!({"override": py_repr(&raw)}),
        )),
        cashpilot_tunnel_spec::TunnelImageError::DevelopmentBuild => ProxyError::tunnel(t(
            "err.proxy_tunnel.worker_development_build_has_no",
            json!({}),
        )),
    }
}

/// Translate a `cashpilot_tunnel_spec::SpecError` using the active request locale.
pub fn translate_spec_err(err: cashpilot_tunnel_spec::SpecError) -> ProxyError {
    match err {
        cashpilot_tunnel_spec::SpecError::UnknownKind(kind) => ProxyError::tunnel_status(
            StatusCode::BAD_REQUEST,
            t(
                "err.proxy_tunnel.unknown_proxy_type",
                json!({"kind": py_repr(&kind)}),
            ),
        ),
        cashpilot_tunnel_spec::SpecError::TailscaleMissingFields => ProxyError::tunnel_status(
            StatusCode::BAD_REQUEST,
            t("err.proxy_tunnel.tailscale_proxy_needs_auth_key", json!({})),
        ),
        cashpilot_tunnel_spec::SpecError::ProxyMissingHostOrPort => ProxyError::tunnel_status(
            StatusCode::BAD_REQUEST,
            t("err.proxy_tunnel.proxy_needs_host_port_between", json!({})),
        ),
        cashpilot_tunnel_spec::SpecError::WireGuard(VpnConfigError { code, params }) => {
            ProxyError::tunnel_status(
                StatusCode::BAD_REQUEST,
                t(&format!("err.vpn_config.{code}"), params),
            )
        }
    }
}

/// Resolve the pinned tunnel image for this worker.
pub fn resolve_tunnel_image(state: &crate::state::WorkerState) -> Result<String, ProxyError> {
    cashpilot_tunnel_spec::tunnel_image(
        state.proxied.tunnel_image_override.as_deref(),
        &state.version,
    )
    .map_err(translate_tunnel_image_err)
}
