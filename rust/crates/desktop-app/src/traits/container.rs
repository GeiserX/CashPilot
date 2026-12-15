//! Async container runtime engine trait, unavailable stub, and gated fake.
//!
//! Covers B19b (Docker engine, lifecycle, drift, GPU, image updates), B19c (proxies,
//! isolation networks), B19f (Secure VM), and B19i (usage stats, runtime events).

use crate::traits::BoxFuture;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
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
pub struct DeploySpec {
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

/// One place a deployed service keeps data on this machine (mirrors Go `runtime.DataMount`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataMount {
    /// Path inside the container.
    pub target: String,
    /// Named volume or host folder for a bind mount.
    pub source: String,
    /// True for a named Docker volume (the only kind `remove` can delete).
    pub volume: bool,
    /// Marks data that cannot be recovered if destroyed.
    pub critical: bool,
    /// Plain description of what is lost if deleted.
    pub holds: String,
}

/// Options controlling container removal (mirrors Go `runtime.RemoveOptions`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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

/// Checked preview of what removing a container would delete (mirrors Go `runtime.RemovalPlan`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalPlan {
    pub slug: String,
    pub name: String,
    /// Container ID captured when planning removal, checked during `remove` to reject stale targets.
    #[serde(default)]
    pub container_id: String,
    #[serde(default)]
    pub volumes: Vec<DataMount>,
    #[serde(default)]
    pub binds: Vec<DataMount>,
    /// False when the service is absent from the catalog, treating every volume as critical.
    #[serde(default)]
    pub catalog_known: bool,
}

impl RemovalPlan {
    /// Report whether deleting data would destroy any critical volume (mirrors Go `HasCritical`).
    pub fn has_critical(&self) -> bool {
        self.volumes.iter().any(|v| v.critical)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerError {
    NotFound(String),
    Unavailable(String),
    Conflict(String),
    Cancelled,
    Timeout(String),
    Failed(String),
}

impl fmt::Display for ContainerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(msg) => write!(f, "container not found: {msg}"),
            Self::Unavailable(msg) => write!(f, "container runtime unavailable: {msg}"),
            Self::Conflict(msg) => write!(f, "container conflict: {msg}"),
            Self::Cancelled => f.write_str("container operation cancelled"),
            Self::Timeout(msg) => write!(f, "container operation timed out: {msg}"),
            Self::Failed(msg) => write!(f, "container operation failed: {msg}"),
        }
    }
}

impl std::error::Error for ContainerError {}

/// Async, cancellable engine trait for Docker / Podman / native earner providers.
pub trait ContainerRuntime: Send + Sync {
    fn status(&self, cancel: CancellationToken) -> BoxFuture<'_, RuntimeStatus>;
    fn list(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Vec<ContainerInfo>, ContainerError>>;
    fn deploy<'a>(
        &'a self,
        spec: &'a DeploySpec,
        progress: &'a (dyn Fn(&str) + Send + Sync),
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ContainerInfo, ContainerError>>;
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
    fn connect_network<'a>(
        &'a self,
        network: &'a str,
        container_id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    fn start<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    fn stop<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        timeout_secs: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    fn restart<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
        timeout_secs: u32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    fn remove<'a>(
        &'a self,
        plan: &'a RemovalPlan,
        instance: u32,
        opts: RemoveOptions,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>>;
    fn plan_removal<'a>(
        &'a self,
        slug: &'a str,
        instance: u32,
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
}

/// Honest production stub wired in the GUI until B19b supplies the real Docker engine.
/// Always reports `available: false` and `reason: "not_implemented"`.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableContainerRuntime;

impl ContainerRuntime for UnavailableContainerRuntime {
    fn status(&self, _cancel: CancellationToken) -> BoxFuture<'_, RuntimeStatus> {
        Box::pin(async {
            RuntimeStatus {
                available: false,
                native_available: false,
                reason: "not_implemented".to_owned(),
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
        _spec: &'a DeploySpec,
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
        _slug: &'a str,
        _instance: u32,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn stop<'a>(
        &'a self,
        _slug: &'a str,
        _instance: u32,
        _timeout_secs: u32,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn restart<'a>(
        &'a self,
        _slug: &'a str,
        _instance: u32,
        _timeout_secs: u32,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), ContainerError>> {
        Box::pin(async { Err(ContainerError::Unavailable("not implemented".to_owned())) })
    }

    fn remove<'a>(
        &'a self,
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
        _instance: u32,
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
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeContainerState {
        status: RuntimeStatus,
        containers: BTreeMap<(String, u32), ContainerInfo>,
        details: BTreeMap<(String, u32), ContainerDetails>,
        digests: BTreeMap<String, (Option<String>, Option<String>)>,
        networks: BTreeMap<String, Vec<String>>,
        events: Vec<ContainerEvent>,
        logs: BTreeMap<(String, u32), Vec<String>>,
        next_id: u64,
        fail_with: Option<ContainerError>,
        calls: Vec<String>,
    }

    /// In-memory fake implementation of [`ContainerRuntime`] for tests and Wave 1 crates.
    pub struct FakeContainerRuntime {
        inner: Mutex<FakeContainerState>,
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

    impl FakeContainerRuntime {
        pub fn new(status: RuntimeStatus) -> Self {
            Self {
                inner: Mutex::new(FakeContainerState {
                    status,
                    ..FakeContainerState::default()
                }),
            }
        }

        pub fn set_status(&self, status: RuntimeStatus) {
            self.inner.lock().unwrap().status = status;
        }

        pub fn set_failure(&self, err: Option<ContainerError>) {
            self.inner.lock().unwrap().fail_with = err;
        }

        pub fn set_digests(&self, image: &str, local: Option<String>, remote: Option<String>) {
            self.inner
                .lock()
                .unwrap()
                .digests
                .insert(image.to_owned(), (local, remote));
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

    impl ContainerRuntime for FakeContainerRuntime {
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
            spec: &'a DeploySpec,
            progress: &'a (dyn Fn(&str) + Send + Sync),
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ContainerInfo, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                progress("starting");
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(spec.instance);
                st.calls.push(format!("deploy:{}:{inst}", spec.slug));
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
                    ..ContainerInfo::default()
                };
                let details = ContainerDetails {
                    container_id: cid,
                    slug: spec.slug.clone(),
                    name,
                    image: spec.image.clone(),
                    image_digest: String::new(),
                    status,
                    env_keys: spec.env.keys().cloned().collect(),
                    labels: spec.labels.clone(),
                    networks: spec.network.clone().into_iter().collect(),
                    mounts: spec.mounts.clone(),
                };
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
                Ok(())
            })
        }

        fn start<'a>(
            &'a self,
            slug: &'a str,
            instance: u32,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(instance);
                st.calls.push(format!("start:{slug}:{inst}"));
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
            slug: &'a str,
            instance: u32,
            _timeout_secs: u32,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(instance);
                st.calls.push(format!("stop:{slug}:{inst}"));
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
                Ok(())
            })
        }

        fn restart<'a>(
            &'a self,
            slug: &'a str,
            instance: u32,
            _timeout_secs: u32,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(instance);
                st.calls.push(format!("restart:{slug}:{inst}"));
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
            plan: &'a RemovalPlan,
            instance: u32,
            opts: RemoveOptions,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(instance);
                st.calls.push(format!("remove:{}:{inst}", plan.slug));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                if opts.delete_data && plan.has_critical() && !opts.allow_critical {
                    return Err(ContainerError::Conflict(format!(
                        "refusing to delete critical volumes for {} without allow_critical",
                        plan.slug
                    )));
                }
                let key = (plan.slug.clone(), inst);
                let expected_id = opts
                    .container_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                    .or_else(|| {
                        if plan.container_id.is_empty() {
                            None
                        } else {
                            Some(plan.container_id.as_str())
                        }
                    });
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
            })
        }

        fn plan_removal<'a>(
            &'a self,
            slug: &'a str,
            instance: u32,
            critical: Option<&'a BTreeMap<String, String>>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<RemovalPlan, ContainerError>> {
            Box::pin(async move {
                check_cancel(&cancel)?;
                let mut st = self.inner.lock().unwrap();
                let inst = normalize_instance(instance);
                st.calls.push(format!("plan_removal:{slug}:{inst}"));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                let key = (slug.to_owned(), inst);
                let details = st.details.get(&key);
                let name = details
                    .map(|d| d.name.clone())
                    .unwrap_or_else(|| container_name(slug, inst));
                let container_id = details.map(|d| d.container_id.clone()).unwrap_or_default();
                let catalog_known = critical.is_some();
                let mut volumes = Vec::new();
                let mut binds = Vec::new();
                if let Some(det) = details {
                    for m in &det.mounts {
                        let is_vol = m.kind == "volume";
                        if is_vol {
                            let (is_crit, holds) = match critical {
                                None => (
                                    true,
                                    "Catalog entry unavailable; volume treated as critical."
                                        .to_owned(),
                                ),
                                Some(map) => match map.get(&m.target) {
                                    Some(desc) => (true, desc.clone()),
                                    None => (false, String::new()),
                                },
                            };
                            volumes.push(DataMount {
                                target: m.target.clone(),
                                source: m.source.clone(),
                                volume: true,
                                critical: is_crit,
                                holds,
                            });
                        } else {
                            binds.push(DataMount {
                                target: m.target.clone(),
                                source: m.source.clone(),
                                volume: false,
                                critical: false,
                                holds: String::new(),
                            });
                        }
                    }
                }
                Ok(RemovalPlan {
                    slug: slug.to_owned(),
                    name,
                    container_id,
                    volumes,
                    binds,
                    catalog_known,
                })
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
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakeContainerRuntime;
