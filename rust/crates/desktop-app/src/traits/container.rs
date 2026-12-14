//! Container runtime engine trait and in-memory fake.
//!
//! Matches the Go `internal/runtime.Provider` surface needed by B19b (Docker
//! engine), B19c (isolation / proxies / native earners), B19f (Secure VM), and
//! B19i (usage / activity / health diagnostics).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;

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

/// Specification for deploying or replacing a single service copy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
}

/// Options controlling container removal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemoveOptions {
    pub remove_volumes: bool,
    pub force: bool,
}

/// Preview of what removing a container would delete (critical-volume guard).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalPlan {
    #[serde(default)]
    pub volumes: Vec<String>,
    #[serde(default)]
    pub critical_paths: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerError {
    NotFound(String),
    Unavailable(String),
    Conflict(String),
    Failed(String),
}

impl fmt::Display for ContainerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(msg) => write!(f, "container not found: {msg}"),
            Self::Unavailable(msg) => write!(f, "container runtime unavailable: {msg}"),
            Self::Conflict(msg) => write!(f, "container conflict: {msg}"),
            Self::Failed(msg) => write!(f, "container operation failed: {msg}"),
        }
    }
}

impl std::error::Error for ContainerError {}

/// Engine trait for Docker / Podman / native earner providers.
pub trait ContainerRuntime: Send + Sync {
    fn status(&self) -> RuntimeStatus;
    fn list(&self) -> Result<Vec<ContainerInfo>, ContainerError>;
    fn deploy(&self, spec: &DeploySpec) -> Result<ContainerInfo, ContainerError>;
    fn start(&self, slug: &str, instance: u32) -> Result<(), ContainerError>;
    fn stop(&self, slug: &str, instance: u32, timeout_secs: u32) -> Result<(), ContainerError>;
    fn restart(&self, slug: &str, instance: u32, timeout_secs: u32) -> Result<(), ContainerError>;
    fn remove(&self, slug: &str, instance: u32, opts: RemoveOptions) -> Result<(), ContainerError>;
    fn plan_removal(
        &self,
        slug: &str,
        critical: &BTreeMap<String, String>,
    ) -> Result<RemovalPlan, ContainerError>;
    fn logs(&self, slug: &str, instance: u32, lines: usize) -> Result<String, ContainerError>;
}

#[derive(Default)]
struct FakeContainerState {
    status: RuntimeStatus,
    containers: BTreeMap<(String, u32), ContainerInfo>,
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

impl ContainerRuntime for FakeContainerRuntime {
    fn status(&self) -> RuntimeStatus {
        self.inner.lock().unwrap().status.clone()
    }

    fn list(&self) -> Result<Vec<ContainerInfo>, ContainerError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push("list".to_owned());
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        Ok(st.containers.values().cloned().collect())
    }

    fn deploy(&self, spec: &DeploySpec) -> Result<ContainerInfo, ContainerError> {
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
                    "expected container {expected}, found {:?}",
                    current
                )));
            }
        }
        st.next_id += 1;
        let info = ContainerInfo {
            slug: spec.slug.clone(),
            container_id: format!("fake-{:012x}", st.next_id),
            name: container_name(&spec.slug, inst),
            image: spec.image.clone(),
            status: if spec.create_only {
                "created".to_owned()
            } else {
                "running".to_owned()
            },
            instance: inst,
            ..ContainerInfo::default()
        };
        st.containers.insert(key, info.clone());
        Ok(info)
    }

    fn start(&self, slug: &str, instance: u32) -> Result<(), ContainerError> {
        let mut st = self.inner.lock().unwrap();
        let inst = normalize_instance(instance);
        st.calls.push(format!("start:{slug}:{inst}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        let c = st
            .containers
            .get_mut(&(slug.to_owned(), inst))
            .ok_or_else(|| ContainerError::NotFound(container_name(slug, inst)))?;
        c.status = "running".to_owned();
        Ok(())
    }

    fn stop(&self, slug: &str, instance: u32, _timeout_secs: u32) -> Result<(), ContainerError> {
        let mut st = self.inner.lock().unwrap();
        let inst = normalize_instance(instance);
        st.calls.push(format!("stop:{slug}:{inst}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        let c = st
            .containers
            .get_mut(&(slug.to_owned(), inst))
            .ok_or_else(|| ContainerError::NotFound(container_name(slug, inst)))?;
        c.status = "exited".to_owned();
        Ok(())
    }

    fn restart(&self, slug: &str, instance: u32, _timeout_secs: u32) -> Result<(), ContainerError> {
        let mut st = self.inner.lock().unwrap();
        let inst = normalize_instance(instance);
        st.calls.push(format!("restart:{slug}:{inst}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        let c = st
            .containers
            .get_mut(&(slug.to_owned(), inst))
            .ok_or_else(|| ContainerError::NotFound(container_name(slug, inst)))?;
        c.status = "running".to_owned();
        Ok(())
    }

    fn remove(
        &self,
        slug: &str,
        instance: u32,
        _opts: RemoveOptions,
    ) -> Result<(), ContainerError> {
        let mut st = self.inner.lock().unwrap();
        let inst = normalize_instance(instance);
        st.calls.push(format!("remove:{slug}:{inst}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        st.containers.remove(&(slug.to_owned(), inst));
        Ok(())
    }

    fn plan_removal(
        &self,
        slug: &str,
        critical: &BTreeMap<String, String>,
    ) -> Result<RemovalPlan, ContainerError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push(format!("plan_removal:{slug}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        Ok(RemovalPlan {
            volumes: vec![format!("cashpilot-{slug}-data")],
            critical_paths: critical.clone(),
        })
    }

    fn logs(&self, slug: &str, instance: u32, lines: usize) -> Result<String, ContainerError> {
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
    }
}
