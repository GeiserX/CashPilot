//! Real CashPilot 4.0 worker runtime: Docker Engine HTTP client (Unix socket + TCP),
//! socket-policy verification, and process-lifetime `WorkerStore` runtime wiring.
#![forbid(unsafe_code)]

pub mod docker;
pub mod owner_migrate;
pub mod runtime;
pub mod viewer;

pub use docker::{
    DEFAULT_DOCKER_HOST, DEFAULT_TIMEOUT, DockerClient, DockerEndpoint, DockerError,
    DockerResponse, MAX_RESPONSE_BYTES, MIGRATOR_STOP_TIMEOUT, WAIT_TIMEOUT, demux_docker_stream,
    demux_logs,
};
pub use runtime::{
    MANAGED_LABEL, OWNER, OWNER_LABEL, PROXY_DIGEST_PATH_ENV, PROXY_POLICY_DIGEST_PATH,
    PROXY_SOCKET_DIR, PendingOwnerMigration, PolicyVerification, StartupSummary, WorkerRuntime,
    WorkerRuntimeError, default_digest_path_for_endpoint, digest_path_for_endpoint, is_ours,
    pending_owner_migration,
};
pub use viewer::{ExecOutput, ExecStream};
