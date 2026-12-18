//! Real CashPilot 4.0 worker runtime: Docker Engine HTTP client (Unix socket + TCP),
//! socket-policy verification, and process-lifetime `WorkerStore` runtime wiring.
#![forbid(unsafe_code)]

pub mod docker;
pub mod runtime;

pub use docker::{
    DEFAULT_DOCKER_HOST, DEFAULT_TIMEOUT, DockerClient, DockerEndpoint, DockerError,
    DockerResponse, MAX_RESPONSE_BYTES, STOP_TIMEOUT,
};
pub use runtime::{
    OWNER, OWNER_LABEL, PolicyVerification, StartupSummary, WorkerRuntime, WorkerRuntimeError,
    default_digest_path_for_endpoint, is_ours,
};
