//! Async OS service registrar engine trait, unavailable stub, and gated fake.
//!
//! Parameterized by [`ServiceDefinition`] so both B19j (per-user login helper
//! L20–L23) and B19f (root LaunchDaemon / Windows SYSTEM scheduled task R13–R16)
//! share one trait.

use crate::traits::BoxFuture;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ServiceScope {
    User,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ServiceTrigger {
    Login,
    Boot,
}

/// Full registration definition for a user or system OS service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDefinition {
    pub label: String,
    pub scope: ServiceScope,
    pub exec_path: String,
    pub args: Vec<String>,
    pub log_dir: Option<PathBuf>,
    pub trigger: ServiceTrigger,
}

/// Snapshot of an OS service registration (matches Go `bgservice.Status` plus
/// registered `exec_path` and `args` for L23 helper-follow).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatus {
    pub installed: bool,
    pub running: bool,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub exec_path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RegistrarError {
    Unsupported(String),
    PermissionDenied(String),
    Cancelled,
    Failed(String),
}

impl fmt::Display for RegistrarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(msg) => write!(f, "service registrar unsupported: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "service registrar permission denied: {msg}"),
            Self::Cancelled => f.write_str("service registrar operation cancelled"),
            Self::Failed(msg) => write!(f, "service registrar failed: {msg}"),
        }
    }
}

impl std::error::Error for RegistrarError {}

/// Async, cancellable engine trait for user and system OS service registrations.
pub trait ServiceRegistrar: Send + Sync {
    /// Whether this is a stand-in that does nothing. See `crate::not_ready`.
    fn stand_in(&self) -> bool {
        false
    }
    fn status<'a>(
        &'a self,
        def: &'a ServiceDefinition,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ServiceStatus, RegistrarError>>;
    fn install<'a>(
        &'a self,
        def: &'a ServiceDefinition,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), RegistrarError>>;
    fn uninstall<'a>(
        &'a self,
        def: &'a ServiceDefinition,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), RegistrarError>>;
    fn stop<'a>(
        &'a self,
        def: &'a ServiceDefinition,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), RegistrarError>>;
    fn replace<'a>(
        &'a self,
        def: &'a ServiceDefinition,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), RegistrarError>>;
}

/// Honest production stub wired until B19j/B19f supply OS service registrars.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableServiceRegistrar;

impl ServiceRegistrar for UnavailableServiceRegistrar {
    fn stand_in(&self) -> bool {
        true
    }

    fn status<'a>(
        &'a self,
        _def: &'a ServiceDefinition,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ServiceStatus, RegistrarError>> {
        Box::pin(async { Err(RegistrarError::Unsupported("not implemented".to_owned())) })
    }

    fn install<'a>(
        &'a self,
        _def: &'a ServiceDefinition,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), RegistrarError>> {
        Box::pin(async { Err(RegistrarError::Unsupported("not implemented".to_owned())) })
    }

    fn uninstall<'a>(
        &'a self,
        _def: &'a ServiceDefinition,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), RegistrarError>> {
        Box::pin(async { Err(RegistrarError::Unsupported("not implemented".to_owned())) })
    }

    fn stop<'a>(
        &'a self,
        _def: &'a ServiceDefinition,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), RegistrarError>> {
        Box::pin(async { Err(RegistrarError::Unsupported("not implemented".to_owned())) })
    }

    fn replace<'a>(
        &'a self,
        _def: &'a ServiceDefinition,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), RegistrarError>> {
        Box::pin(async { Err(RegistrarError::Unsupported("not implemented".to_owned())) })
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Clone)]
    struct Entry {
        running: bool,
        def: ServiceDefinition,
    }

    #[derive(Default)]
    struct FakeRegistrarState {
        entries: BTreeMap<(ServiceScope, String), Entry>,
        fail_with: Option<RegistrarError>,
        calls: Vec<String>,
    }

    /// In-memory fake implementation of [`ServiceRegistrar`].
    #[derive(Default)]
    pub struct FakeServiceRegistrar {
        inner: Mutex<FakeRegistrarState>,
    }

    impl FakeServiceRegistrar {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn set_failure(&self, err: Option<RegistrarError>) {
            self.inner.lock().unwrap().fail_with = err;
        }

        pub fn calls(&self) -> Vec<String> {
            self.inner.lock().unwrap().calls.clone()
        }
    }

    impl ServiceRegistrar for FakeServiceRegistrar {
        fn status<'a>(
            &'a self,
            def: &'a ServiceDefinition,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<ServiceStatus, RegistrarError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(RegistrarError::Cancelled);
                }
                let st = self.inner.lock().unwrap();
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                match st.entries.get(&(def.scope, def.label.clone())) {
                    Some(e) => Ok(ServiceStatus {
                        installed: true,
                        running: e.running,
                        label: e.def.label.clone(),
                        exec_path: e.def.exec_path.clone(),
                        args: e.def.args.clone(),
                    }),
                    None => Ok(ServiceStatus {
                        installed: false,
                        running: false,
                        label: def.label.clone(),
                        exec_path: String::new(),
                        args: Vec::new(),
                    }),
                }
            })
        }

        fn install<'a>(
            &'a self,
            def: &'a ServiceDefinition,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), RegistrarError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(RegistrarError::Cancelled);
                }
                let mut st = self.inner.lock().unwrap();
                st.calls
                    .push(format!("install:{}:{}", def.label, def.exec_path));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.entries.insert(
                    (def.scope, def.label.clone()),
                    Entry {
                        running: true,
                        def: def.clone(),
                    },
                );
                Ok(())
            })
        }

        fn uninstall<'a>(
            &'a self,
            def: &'a ServiceDefinition,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), RegistrarError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(RegistrarError::Cancelled);
                }
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!("uninstall:{}", def.label));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.entries.remove(&(def.scope, def.label.clone()));
                Ok(())
            })
        }

        fn stop<'a>(
            &'a self,
            def: &'a ServiceDefinition,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), RegistrarError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(RegistrarError::Cancelled);
                }
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!("stop:{}", def.label));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                if let Some(e) = st.entries.get_mut(&(def.scope, def.label.clone())) {
                    e.running = false;
                }
                Ok(())
            })
        }

        fn replace<'a>(
            &'a self,
            def: &'a ServiceDefinition,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), RegistrarError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(RegistrarError::Cancelled);
                }
                let mut st = self.inner.lock().unwrap();
                st.calls
                    .push(format!("replace:{}:{}", def.label, def.exec_path));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.entries.insert(
                    (def.scope, def.label.clone()),
                    Entry {
                        running: true,
                        def: def.clone(),
                    },
                );
                Ok(())
            })
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakeServiceRegistrar;
