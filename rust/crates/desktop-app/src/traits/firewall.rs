//! Firewall and LAN-fence engine trait and in-memory fake.
//!
//! Covers both the Windows inbound rule for the server-commands worker API
//! (B19e: F09, F10, F33) and the Docker LAN fence status/reconciliation
//! (B19c: R37, S25).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;

/// Specification of a named host firewall rule (e.g. Windows inbound TCP rule).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallRuleSpec {
    pub id: String,
    pub display_name: String,
    pub program: String,
    pub port: u16,
    #[serde(default)]
    pub remote_subnets: Vec<String>,
}

/// Observed state of a named host firewall rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallRuleState {
    pub found: bool,
    pub program: String,
    pub enabled: bool,
}

/// LAN fence status snapshot (matches Go `runtime.FenceStatus`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FenceState {
    pub mode: String,
    pub active: bool,
    #[serde(default)]
    pub outside: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirewallError {
    ElevationRequired(String),
    Unsupported(String),
    Failed(String),
}

impl fmt::Display for FirewallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ElevationRequired(msg) => write!(f, "firewall elevation required: {msg}"),
            Self::Unsupported(msg) => write!(f, "firewall unsupported: {msg}"),
            Self::Failed(msg) => write!(f, "firewall operation failed: {msg}"),
        }
    }
}

impl std::error::Error for FirewallError {}

/// Engine trait for host firewall rules and LAN-fence reconciliation.
pub trait Firewall: Send + Sync {
    fn rule_needed(&self) -> bool;
    fn read_rule(
        &self,
        id: &str,
        port: u16,
        subnets: &[String],
    ) -> Result<FirewallRuleState, FirewallError>;
    fn ensure_rule(&self, spec: &FirewallRuleSpec) -> Result<(), FirewallError>;
    fn remove_rule(&self, id: &str) -> Result<(), FirewallError>;
    fn fence_status(&self) -> FenceState;
    fn reconcile_fence(&self) -> Result<FenceState, FirewallError>;
}

struct FakeFirewallState {
    needed: bool,
    rules: BTreeMap<String, FirewallRuleSpec>,
    fence: FenceState,
    fail_with: Option<FirewallError>,
    calls: Vec<String>,
}

/// In-memory fake implementation of [`Firewall`].
pub struct FakeFirewall {
    inner: Mutex<FakeFirewallState>,
}

impl Default for FakeFirewall {
    fn default() -> Self {
        Self::new(
            false,
            FenceState {
                mode: "on".to_owned(),
                active: true,
                outside: Vec::new(),
                reason: String::new(),
            },
        )
    }
}

impl FakeFirewall {
    pub fn new(rule_needed: bool, fence: FenceState) -> Self {
        Self {
            inner: Mutex::new(FakeFirewallState {
                needed: rule_needed,
                rules: BTreeMap::new(),
                fence,
                fail_with: None,
                calls: Vec::new(),
            }),
        }
    }

    pub fn set_fence(&self, fence: FenceState) {
        self.inner.lock().unwrap().fence = fence;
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

    fn read_rule(
        &self,
        id: &str,
        _port: u16,
        _subnets: &[String],
    ) -> Result<FirewallRuleState, FirewallError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push(format!("read_rule:{id}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        match st.rules.get(id) {
            Some(spec) => Ok(FirewallRuleState {
                found: true,
                program: spec.program.clone(),
                enabled: true,
            }),
            None => Ok(FirewallRuleState::default()),
        }
    }

    fn ensure_rule(&self, spec: &FirewallRuleSpec) -> Result<(), FirewallError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push(format!("ensure_rule:{}", spec.id));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        st.rules.insert(spec.id.clone(), spec.clone());
        Ok(())
    }

    fn remove_rule(&self, id: &str) -> Result<(), FirewallError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push(format!("remove_rule:{id}"));
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        st.rules.remove(id);
        Ok(())
    }

    fn fence_status(&self) -> FenceState {
        self.inner.lock().unwrap().fence.clone()
    }

    fn reconcile_fence(&self) -> Result<FenceState, FirewallError> {
        let mut st = self.inner.lock().unwrap();
        st.calls.push("reconcile_fence".to_owned());
        if let Some(ref err) = st.fail_with {
            return Err(err.clone());
        }
        Ok(st.fence.clone())
    }
}
