//! Real CashPilot 4.0 worker runtime: Docker Engine HTTP client (Unix socket + TCP),
//! `migrate-owners` ported from `app/owner_migrate.py`, socket-policy verification,
//! and process-lifetime `WorkerStore` runtime wiring.
#![forbid(unsafe_code)]

pub mod docker;
pub mod owner_migrate;
pub mod runtime;

pub use docker::{DockerClient, DockerEndpoint, DockerError, DockerResponse};
pub use owner_migrate::{
    BACKUP_LABEL, BACKUP_SUFFIX, BUILTIN_NETWORKS, DEFAULT_DOCKER_HOST, FENCE_LABEL, HELPER_KINDS,
    HELPER_LABEL, HELPER_NAME, MigrationError, MigrationReport, Migrator, OWNER, OWNER_LABEL,
    RECREATED_LABEL, State, backup_name, create_body, is_ours, is_owned,
    parse_compose_volume_pairs, validate_docker_host,
};
pub use runtime::{PolicyVerification, WorkerRuntime, WorkerRuntimeError};
