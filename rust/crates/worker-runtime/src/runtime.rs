//! Real CashPilot 4.0 worker runtime: opens `WorkerStore` (keeping the store and its
//! process-lifetime lock alive for the entire process lifetime — never dropped),
//! verifies the socket-proxy policy digest via `cashpilot-socket-policy`, and
//! communicates with Docker via `DockerClient`.

use std::fmt;
use std::path::Path;

use cashpilot_config::WorkerSettings;
use cashpilot_socket_policy::{PolicyError, digest as expected_policy_digest, read_digest_file};
use cashpilot_store_worker::{WorkerStore, WorkerStoreError};

use crate::docker::{DockerClient, DockerError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyVerification {
    Matched { expected: String },
    Mismatch { expected: String, actual: String },
    Missing { expected: String },
}

#[derive(Debug)]
pub enum WorkerRuntimeError {
    Store(WorkerStoreError),
    Docker(DockerError),
    Policy(PolicyError),
    Io(std::io::Error),
}

impl fmt::Display for WorkerRuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "worker store error: {e}"),
            Self::Docker(e) => write!(f, "docker error: {e}"),
            Self::Policy(e) => write!(f, "socket policy error: {e}"),
            Self::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for WorkerRuntimeError {}

impl From<WorkerStoreError> for WorkerRuntimeError {
    fn from(e: WorkerStoreError) -> Self {
        Self::Store(e)
    }
}

impl From<DockerError> for WorkerRuntimeError {
    fn from(e: DockerError) -> Self {
        Self::Docker(e)
    }
}

impl From<PolicyError> for WorkerRuntimeError {
    fn from(e: PolicyError) -> Self {
        Self::Policy(e)
    }
}

impl From<std::io::Error> for WorkerRuntimeError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Owns the live `WorkerStore` (and its process-lifetime `MigrateLock`) plus Docker & policy wiring.
pub struct WorkerRuntime {
    pub store: WorkerStore,
    pub settings: WorkerSettings,
    pub docker: DockerClient,
    pub policy_digest: String,
}

impl WorkerRuntime {
    /// Open `WorkerStore` (holding its lifetime lock for the duration of `WorkerRuntime`),
    /// compute the expected socket-policy digest, and bind the `DockerClient`.
    pub fn start(settings: WorkerSettings, docker_host: &str) -> Result<Self, WorkerRuntimeError> {
        let in_container = Path::new("/.dockerenv").exists();
        let (store, _report) =
            WorkerStore::open(&settings.common.data_dir, &settings.name, in_container)?;
        let docker = DockerClient::from_host(docker_host)?;
        let policy_digest = expected_policy_digest()?;
        Ok(Self {
            store,
            settings,
            docker,
            policy_digest,
        })
    }

    /// Compare the socket-proxy's published `policy.digest` file against this worker's
    /// embedded `cashpilot-socket-policy` digest.
    pub fn verify_policy_digest_file(
        &self,
        digest_path: &Path,
    ) -> Result<PolicyVerification, WorkerRuntimeError> {
        let Some(actual) = read_digest_file(digest_path)? else {
            return Ok(PolicyVerification::Missing {
                expected: self.policy_digest.clone(),
            });
        };
        if actual == self.policy_digest {
            Ok(PolicyVerification::Matched {
                expected: self.policy_digest.clone(),
            })
        } else {
            Ok(PolicyVerification::Mismatch {
                expected: self.policy_digest.clone(),
                actual,
            })
        }
    }

    /// List managed worker containers from the real Docker daemon.
    pub async fn inventory_containers(&self) -> Result<Vec<serde_json::Value>, WorkerRuntimeError> {
        let all = self.docker.list_containers(true).await?;
        Ok(all
            .into_iter()
            .filter(|c| crate::owner_migrate::is_ours(c.get("Labels").and_then(|v| v.as_object())))
            .collect())
    }
}
