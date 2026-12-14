//! OS background service registrar engine trait and in-memory fake.
//!
//! Matches Go `internal/bgservice` (`Agent`, `Stopper`, `Replacer`) for B19j
//! (L20–L23) and B19f (Secure VM root service registrations).

use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Mutex;

/// Snapshot of the OS service registration (matches Go `bgservice.Status`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatus {
    pub installed: bool,
    pub running: bool,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrarError {
    Unsupported(String),
    PermissionDenied(String),
    Failed(String),
}

impl fmt::Display for RegistrarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(msg) => write!(f, "service registrar unsupported: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "service registrar permission denied: {msg}"),
            Self::Failed(msg) => write!(f, "service registrar failed: {msg}"),
        }
    }
}

impl std::error::Error for RegistrarError {}

/// Engine trait for registering, stopping, replacing, and removing the OS
/// background helper (LaunchAgent, systemd --user unit, Scheduled Task).
pub trait ServiceRegistrar: Send + Sync {
    fn status(&self) -> Result<ServiceStatus, RegistrarError>;
    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), RegistrarError>;
    fn uninstall(&self) -> Result<(), RegistrarError>;
    fn stop(&self) -> Result<(), RegistrarError>;
    fn replace(&self, exec_path: &str, args: &[String]) -> Result<(), RegistrarError>;
}

struct FakeRegistrarState {
    label: String,
    installed: bool,
    running: bool,
    exec_path: String,
    args: Vec<String>,
    fail_with: Option<RegistrarError>,
    calls: Vec<String>,
}

/// In-memory fake implementation of [`ServiceRegistrar`].
pub struct FakeServiceRegistrar {
    inner: Mutex<FakeRegistrarState>,
}

impl Default for FakeServiceRegistrar {
    fn default() -> Self {
        Self::new(cashpilot_desktop_runtime::helper::DEFAULT_LABEL)
    }
}

impl FakeServiceRegistrar {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            inner: Mutex::new(FakeRegistrarState {
                label: label.into(),
                installed: false,
                running: false,
                exec_path: String::new(),
                args: Vec::new(),
                fail_with: None,
                calls: Vec::new(),
            }),
        }
    }

    pub fn set_failure(&self, err: Option<RegistrarError>) {
        self.inner.lock().unwrap().fail_with = err;
    }

    pub fn exec_path(&self) -> String {
        self.inner.lock().unwrap().exec_path.clone()
    }

    pub fn args(&self) -> Vec<String> {
        self.inner.lock().unwrap().args.clone()
    }

    pub fn calls(&self) -> Vec<String> {
        self.inner.lock().unwrap().calls.clone()
    }
}

impl ServiceRegistrar for FakeServiceRegistrar {
    fn status(&self) -> Result<ServiceStatus, RegistrarError> {
        let st = self.inner.lock().unwrap();
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        Ok(ServiceStatus {
            installed: st.installed,
            running: st.running,
            label: st.label.clone(),
        })
    }

    fn install(&self, exec_path: &str, args: &[String]) -> Result<(), RegistrarError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push(format!("install:{exec_path}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        st.installed = true;
        st.running = true;
        st.exec_path = exec_path.to_owned();
        st.args = args.to_vec();
        Ok(())
    }

    fn uninstall(&self) -> Result<(), RegistrarError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push("uninstall".to_owned());
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        st.installed = false;
        st.running = false;
        st.exec_path.clear();
        st.args.clear();
        Ok(())
    }

    fn stop(&self) -> Result<(), RegistrarError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push("stop".to_owned());
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        st.running = false;
        Ok(())
    }

    fn replace(&self, exec_path: &str, args: &[String]) -> Result<(), RegistrarError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push(format!("replace:{exec_path}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        st.installed = true;
        st.running = true;
        st.exec_path = exec_path.to_owned();
        st.args = args.to_vec();
        Ok(())
    }
}
