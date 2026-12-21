//! Real CashPilot 4.0 worker runtime: opens `WorkerStore` (keeping the store and its
//! process-lifetime lock alive for the entire process lifetime — never dropped),
//! verifies the socket-proxy policy digest via `cashpilot-socket-policy`, and
//! communicates with Docker via `DockerClient`.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use cashpilot_config::WorkerSettings;
use cashpilot_socket_policy::{PolicyError, digest as expected_policy_digest, read_digest_file};
use cashpilot_store_worker::{WorkerStore, WorkerStoreError};
use serde_json::{Map, Value};

use crate::docker::{DockerClient, DockerEndpoint, DockerError};

pub const OWNER_LABEL: &str = "cashpilot.deployed-by";
pub const OWNER: &str = "worker";
/// Label applied to every CashPilot-managed container, matching `app/orchestrator.py` `LABEL_MANAGED`.
pub const MANAGED_LABEL: &str = "cashpilot.managed";

/// Returns true iff `labels` marks a CashPilot-deployed container (`worker` or `direct`).
pub fn is_ours(labels: Option<&Map<String, Value>>) -> bool {
    matches!(
        labels
            .and_then(|m| m.get(OWNER_LABEL))
            .and_then(Value::as_str),
        Some("worker" | "direct")
    )
}

/// Socket-proxy directory, matching `app/orchestrator.py` `PROXY_SOCKET_DIR`.
pub const PROXY_SOCKET_DIR: &str = "/run/cashpilot-docker";
/// Default socket-proxy policy digest file path, matching `app/orchestrator.py` `PROXY_POLICY_DIGEST_PATH`.
pub const PROXY_POLICY_DIGEST_PATH: &str = "/run/cashpilot-docker/policy.digest";
/// Environment variable overriding `PROXY_POLICY_DIGEST_PATH`, matching `app/orchestrator.py:359`.
pub const PROXY_DIGEST_PATH_ENV: &str = "CP_PROXY_DIGEST_PATH";

/// Derive the expected `policy.digest` path from a Docker endpoint and optional
/// `CP_PROXY_DIGEST_PATH` override.
/// Matches Python (`app/orchestrator.py:294-296, 345-359`): only check when `proxied()` is true,
/// i.e. `DOCKER_HOST` points into `/run/cashpilot-docker/`. Returns `None` for non-proxied
/// sockets (e.g. raw `/var/run/docker.sock`) and TCP endpoints so startup stays silent.
pub fn digest_path_for_endpoint(
    endpoint: &DockerEndpoint,
    env_override: Option<&str>,
) -> Option<PathBuf> {
    match endpoint {
        DockerEndpoint::Unix(sock_path) => {
            let proxied = sock_path
                .parent()
                .is_some_and(|dir| dir.starts_with(PROXY_SOCKET_DIR));
            if !proxied {
                return None;
            }
            let path = env_override
                .filter(|s| !s.is_empty())
                .unwrap_or(PROXY_POLICY_DIGEST_PATH);
            Some(PathBuf::from(path))
        }
        DockerEndpoint::Tcp { .. } => None,
    }
}

/// Derive the expected `policy.digest` path using the current process's `CP_PROXY_DIGEST_PATH`.
pub fn default_digest_path_for_endpoint(endpoint: &DockerEndpoint) -> Option<PathBuf> {
    let env_override = std::env::var(PROXY_DIGEST_PATH_ENV).ok();
    digest_path_for_endpoint(endpoint, env_override.as_deref())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyVerification {
    /// Skipped because the worker is not using the socket proxy (`!proxied()`).
    Skipped,
    Matched {
        expected: String,
    },
    Mismatch {
        expected: String,
        actual: String,
    },
    Missing {
        expected: String,
    },
    Unreadable {
        expected: String,
        error: String,
    },
}

impl PolicyVerification {
    /// Human-readable warning when the proxy policy digest does not match or cannot be read.
    /// Returns `None` when skipped or matched. Matches Python (`app/orchestrator.py:353-359`):
    /// warn, never refuse.
    pub fn warning_message(&self, digest_path: &Path) -> Option<String> {
        match self {
            Self::Skipped | Self::Matched { .. } => None,
            Self::Missing { expected } => Some(format!(
                "WARNING: socket proxy policy digest file {} is missing (expected {expected}); continuing",
                digest_path.display()
            )),
            Self::Mismatch { expected, actual } => Some(format!(
                "WARNING: socket proxy policy digest mismatch in {}: found {actual}, expected {expected}; continuing",
                digest_path.display()
            )),
            Self::Unreadable { expected, error } => Some(format!(
                "WARNING: could not read socket proxy policy digest file {} ({error}; expected {expected}); continuing",
                digest_path.display()
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupSummary {
    pub policy: PolicyVerification,
    pub managed_containers: usize,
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
    /// Accepts `unix://` and plaintext `tcp://` / `http://` with an explicit non-zero port and no
    /// path, query, or fragment (matching 3.x `docker.from_env()` and `docs/gpu.md:79-81`);
    /// `https://` (TLS), `ssh://`, and `npipe://` are refused as not supported in 4.0 yet.
    /// `DOCKER_TLS_VERIFY` and `DOCKER_CERT_PATH` are refused for `tcp://` / `http://` endpoints
    /// and ignored for `unix://` sockets, matching `docker-py`.
    pub fn start(settings: WorkerSettings, docker_host: &str) -> Result<Self, WorkerRuntimeError> {
        let endpoint = DockerEndpoint::parse(docker_host)?;
        if matches!(endpoint, DockerEndpoint::Tcp { .. }) {
            if settings.containers.docker_tls_verify.is_some()
                || settings.containers.docker_tls_verify_unreadable
            {
                return Err(WorkerRuntimeError::Docker(DockerError::InvalidEndpoint(
                    "DOCKER_TLS_VERIFY (TLS) is not supported in 4.0 yet".into(),
                )));
            }
            if settings.containers.docker_cert_path.is_some()
                || settings.containers.docker_cert_path_unreadable
            {
                return Err(WorkerRuntimeError::Docker(DockerError::InvalidEndpoint(
                    "DOCKER_CERT_PATH (TLS) is not supported in 4.0 yet".into(),
                )));
            }
        }
        let in_container = Path::new("/.dockerenv").exists();
        let (store, _report) =
            WorkerStore::open(&settings.common.data_dir, &settings.name, in_container)?;
        let docker = DockerClient::new(endpoint);
        let policy_digest = expected_policy_digest()?;
        Ok(Self {
            store,
            settings,
            docker,
            policy_digest,
        })
    }

    /// Compare the socket-proxy's published `policy.digest` file against this worker's
    /// embedded `cashpilot-socket-policy` digest. Never fails on an unreadable or missing
    /// file so `serve` warns and continues (matching `app/orchestrator.py:353-359`).
    pub fn verify_policy_digest_file(&self, digest_path: &Path) -> PolicyVerification {
        match read_digest_file(digest_path) {
            Ok(None) => PolicyVerification::Missing {
                expected: self.policy_digest.clone(),
            },
            Ok(Some(actual)) if actual == self.policy_digest => PolicyVerification::Matched {
                expected: self.policy_digest.clone(),
            },
            Ok(Some(actual)) => PolicyVerification::Mismatch {
                expected: self.policy_digest.clone(),
                actual,
            },
            Err(err) => PolicyVerification::Unreadable {
                expected: self.policy_digest.clone(),
                error: err.to_string(),
            },
        }
    }

    /// Run startup checks against Docker: ping, verify `policy.digest` when proxied (warn only,
    /// never refuse; skipped when `digest_path` is `None`), and perform the initial
    /// managed-container inventory.
    pub async fn startup_check(
        &self,
        digest_path: Option<&Path>,
    ) -> Result<StartupSummary, WorkerRuntimeError> {
        self.docker.ping().await?;
        let policy = match digest_path {
            Some(path) => self.verify_policy_digest_file(path),
            None => PolicyVerification::Skipped,
        };
        let containers = self.inventory_containers().await?;
        Ok(StartupSummary {
            policy,
            managed_containers: containers.len(),
        })
    }

    /// List managed worker containers from the real Docker daemon using the server-side
    /// `filters={"label":["cashpilot.managed=true"]}` query, matching 3.x
    /// (`app/orchestrator.py:3849, :5640`).
    pub async fn inventory_containers(&self) -> Result<Vec<Value>, WorkerRuntimeError> {
        let filters = serde_json::json!({
            "label": [format!("{MANAGED_LABEL}=true")]
        });
        Ok(self
            .docker
            .list_containers_with_filters(true, Some(&filters))
            .await?)
    }
}

/// What `migrate-owners` would still do on this Docker host (`app/owner_migrate.py:479-504`,
/// `_new_plans`), for `cashpilot-worker check`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PendingOwnerMigration {
    /// Named volumes mounted by a CashPilot container (`cashpilot.deployed-by` `worker` or
    /// `direct`) that lack `cashpilot.deployed-by=worker`, sorted.
    pub volumes: Vec<String>,
    /// Containers deployed before workers (`cashpilot.deployed-by=direct`): each is recreated
    /// with the worker label even when it mounts no such volume. Names without the leading
    /// `/`, sorted.
    pub direct_containers: Vec<String>,
}

impl PendingOwnerMigration {
    pub fn is_empty(&self) -> bool {
        self.volumes.is_empty() && self.direct_containers.is_empty()
    }
}

/// Inspect the containers CashPilot deployed and report what `migrate-owners` would migrate:
/// the unlabelled volumes they mount and the `direct` containers it recreates.
pub async fn pending_owner_migration(
    docker: &DockerClient,
) -> Result<PendingOwnerMigration, DockerError> {
    let filters = serde_json::json!({
        "label": [OWNER_LABEL]
    });
    let containers = docker
        .list_containers_with_filters(true, Some(&filters))
        .await?;
    let mut candidate_volumes = BTreeSet::new();
    let mut direct = BTreeSet::new();
    for c in containers {
        let labels = c.get("Labels").and_then(Value::as_object);
        if !is_ours(labels) {
            continue;
        }
        if labels
            .and_then(|m| m.get(OWNER_LABEL))
            .and_then(Value::as_str)
            != Some(OWNER)
        {
            let name = c
                .get("Names")
                .and_then(Value::as_array)
                .and_then(|names| names.first())
                .and_then(Value::as_str)
                .map(|n| n.trim_start_matches('/'))
                .filter(|n| !n.is_empty())
                .or_else(|| c.get("Id").and_then(Value::as_str))
                .unwrap_or_default();
            direct.insert(name.to_owned());
        }
        if let Some(mounts) = c.get("Mounts").and_then(Value::as_array) {
            for mount in mounts {
                if mount.get("Type").and_then(Value::as_str) == Some("volume")
                    && let Some(name) = mount
                        .get("Name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    candidate_volumes.insert(name.to_owned());
                }
            }
        }
    }
    let mut volumes = Vec::new();
    for name in candidate_volumes {
        match docker.inspect_volume(&name).await {
            Ok(vol) => {
                let owned = vol
                    .get("Labels")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get(OWNER_LABEL))
                    .and_then(Value::as_str)
                    == Some(OWNER);
                if !owned {
                    volumes.push(name);
                }
            }
            Err(DockerError::NotFound(_)) => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(PendingOwnerMigration {
        volumes,
        direct_containers: direct.into_iter().collect(),
    })
}
