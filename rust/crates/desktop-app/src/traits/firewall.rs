//! Async host firewall engine trait (Windows inbound server-commands rule, F09/F10/F33).
//!
//! The Docker LAN fence lives on its own [`super::LanFence`] trait.

use crate::i18n::say;
use crate::traits::BoxFuture;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

/// Specification of a named host firewall rule (Windows inbound TCP rule).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallRuleSpec {
    pub id: String,
    pub display_name: String,
    pub program: String,
    pub port: u16,
    pub protocol: String,
    pub direction: String,
    pub action: String,
    pub profile: String,
    #[serde(default)]
    pub remote_subnets: Vec<String>,
    #[serde(default)]
    pub remove_conflicting_blocks: bool,
}

/// Guard passed to elevated firewall writes so a stale admin prompt cannot race
/// a newer pairing revision (matches Go `runFirewallScript`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallRuleGuard {
    pub pairing_path: PathBuf,
    pub pairing_revision: String,
}

/// Observed state of a named host firewall rule (matches Go `namedFirewallRuleScript`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallRuleState {
    pub found: bool,
    /// The program that the rule lets in, empty when the rule is not as this app makes it.
    pub program: String,
    /// The program that the rule names, whatever else it says. Empty when that cannot be read.
    pub made_for: String,
    pub enabled: bool,
    pub direction: String,
    pub action: String,
    pub profile: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FirewallError {
    /// User declined the OS elevation prompt (e.g. Windows UAC "No").
    ElevationCancelled(String),
    ElevationRequired(String),
    Unsupported(String),
    Cancelled,
    Failed(String),
}

impl fmt::Display for FirewallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ElevationCancelled(msg) => write!(f, "firewall elevation cancelled: {msg}"),
            Self::ElevationRequired(msg) => write!(f, "firewall elevation required: {msg}"),
            Self::Unsupported(msg) => write!(f, "firewall unsupported: {msg}"),
            // What cancels it is the end of the app.
            Self::Cancelled => f.write_str(&say("go.runtime.lock.closing", &[])),
            Self::Failed(msg) => write!(f, "firewall operation failed: {msg}"),
        }
    }
}

impl std::error::Error for FirewallError {}

/// Async, cancellable engine trait for host firewall rule management (B19e).
pub trait Firewall: Send + Sync {
    /// Whether this is a stand-in that does nothing. See `crate::not_ready`.
    fn stand_in(&self) -> bool {
        false
    }
    fn rule_needed(&self) -> bool;
    fn read_rule<'a>(
        &'a self,
        id: &'a str,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>>;
    fn ensure_rule<'a>(
        &'a self,
        spec: &'a FirewallRuleSpec,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>>;
    fn remove_rule<'a>(
        &'a self,
        id: &'a str,
        guard: Option<&'a FirewallRuleGuard>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>>;
}

/// Honest production stub wired until B19e supplies the Windows firewall engine.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableFirewall;

impl Firewall for UnavailableFirewall {
    fn stand_in(&self) -> bool {
        true
    }

    fn rule_needed(&self) -> bool {
        cfg!(target_os = "windows")
    }

    fn read_rule<'a>(
        &'a self,
        _id: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
        Box::pin(async { Err(FirewallError::Unsupported("not implemented".to_owned())) })
    }

    fn ensure_rule<'a>(
        &'a self,
        _spec: &'a FirewallRuleSpec,
        _guard: Option<&'a FirewallRuleGuard>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async { Err(FirewallError::Unsupported("not implemented".to_owned())) })
    }

    fn remove_rule<'a>(
        &'a self,
        _id: &'a str,
        _guard: Option<&'a FirewallRuleGuard>,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), FirewallError>> {
        Box::pin(async { Err(FirewallError::Unsupported("not implemented".to_owned())) })
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct FakeFirewallState {
        needed: bool,
        rules: BTreeMap<String, FirewallRuleSpec>,
        fail_with: Option<FirewallError>,
        calls: Vec<String>,
    }

    /// In-memory fake implementation of [`Firewall`].
    pub struct FakeFirewall {
        inner: Mutex<FakeFirewallState>,
    }

    impl Default for FakeFirewall {
        fn default() -> Self {
            Self::new(false)
        }
    }

    impl FakeFirewall {
        pub fn new(rule_needed: bool) -> Self {
            Self {
                inner: Mutex::new(FakeFirewallState {
                    needed: rule_needed,
                    rules: BTreeMap::new(),
                    fail_with: None,
                    calls: Vec::new(),
                }),
            }
        }

        pub fn set_failure(&self, err: Option<FirewallError>) {
            self.inner.lock().unwrap().fail_with = err;
        }

        pub fn calls(&self) -> Vec<String> {
            self.inner.lock().unwrap().calls.clone()
        }
    }

    impl Firewall for FakeFirewall {
        fn rule_needed(&self) -> bool {
            self.inner.lock().unwrap().needed
        }

        fn read_rule<'a>(
            &'a self,
            id: &'a str,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<FirewallRuleState, FirewallError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(FirewallError::Cancelled);
                }
                let mut st = self.inner.lock().unwrap();
                st.calls.push(format!("read_rule:{id}"));
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                match st.rules.get(id) {
                    Some(spec) => Ok(FirewallRuleState {
                        found: true,
                        program: spec.program.clone(),
                        made_for: spec.program.clone(),
                        enabled: true,
                        direction: spec.direction.clone(),
                        action: spec.action.clone(),
                        profile: spec.profile.clone(),
                    }),
                    None => Ok(FirewallRuleState::default()),
                }
            })
        }

        fn ensure_rule<'a>(
            &'a self,
            spec: &'a FirewallRuleSpec,
            guard: Option<&'a FirewallRuleGuard>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), FirewallError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(FirewallError::Cancelled);
                }
                if let Some(g) = guard {
                    verify_pairing_guard(g)?;
                }
                let mut st = self.inner.lock().map_err(|_| {
                    FirewallError::Failed("firewall fake mutex poisoned".to_owned())
                })?;
                let tag = match guard {
                    Some(g) => format!("ensure_rule:{}:rev={}", spec.id, g.pairing_revision),
                    None => format!("ensure_rule:{}", spec.id),
                };
                st.calls.push(tag);
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.rules.insert(spec.id.clone(), spec.clone());
                Ok(())
            })
        }

        fn remove_rule<'a>(
            &'a self,
            id: &'a str,
            guard: Option<&'a FirewallRuleGuard>,
            cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), FirewallError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(FirewallError::Cancelled);
                }
                if let Some(g) = guard {
                    verify_pairing_guard(g)?;
                }
                let mut st = self.inner.lock().map_err(|_| {
                    FirewallError::Failed("firewall fake mutex poisoned".to_owned())
                })?;
                let tag = match guard {
                    Some(g) => format!("remove_rule:{id}:rev={}", g.pairing_revision),
                    None => format!("remove_rule:{id}"),
                };
                st.calls.push(tag);
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                st.rules.remove(id);
                Ok(())
            })
        }
    }

    fn verify_pairing_guard(guard: &FirewallRuleGuard) -> Result<(), FirewallError> {
        if guard.pairing_revision.is_empty() {
            return Err(FirewallError::Failed(
                "firewall guard has empty pairing revision".to_owned(),
            ));
        }
        // A guarded write needs proof that the pairing revision is current. A missing,
        // unreadable or malformed pairing.json is no proof, so the write is refused.
        let raw = std::fs::read_to_string(&guard.pairing_path).map_err(|e| {
            FirewallError::Failed(format!("cannot read pairing.json for the guard: {e}"))
        })?;
        let val = serde_json::from_str::<serde_json::Value>(&raw).map_err(|e| {
            FirewallError::Failed(format!("invalid pairing.json for the guard: {e}"))
        })?;
        let rev = val
            .get("revision")
            .and_then(|v| v.as_str())
            .ok_or_else(|| FirewallError::Failed("pairing.json has no revision".to_owned()))?;
        if rev != guard.pairing_revision {
            return Err(FirewallError::Failed(format!(
                "stale pairing revision: expected {}, found {rev}",
                guard.pairing_revision
            )));
        }
        Ok(())
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakeFirewall;
