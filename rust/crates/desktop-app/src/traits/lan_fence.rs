//! Async LAN-fence engine trait (split out of `Firewall`, implemented by Docker).
//!
//! Matches Go `internal/runtime/lanfence.go` (`FenceStatus`, `fenceController`,
//! `knownEgress`) for B19b/B19c (`R37`, `R39`, `S25`).

use crate::traits::{BoxFuture, FirewallError};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// LAN fence status matching Go `runtime.FenceStatus` JSON fields verbatim.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FenceStatus {
    /// `"off"`, `"on"`, `"legacy"`, `"unsupported"`, or `""` when Docker is unreachable.
    pub mode: String,
    /// `"auto"`, `"on"`, or `"off"`.
    pub setting: String,
    /// `"applied"`, `"reduced"`, `"failed"`, `"unsupported"`, or `"n/a"`.
    pub state: String,
    pub backend: String,
    pub error: String,
    #[serde(default)]
    pub outside: Vec<String>,
    #[serde(default)]
    pub inside: Vec<String>,
    #[serde(default)]
    pub outside_stopped: Vec<String>,
    #[serde(default)]
    pub waiting: Vec<String>,
    /// The ID of the network that is filtered now. Empty unless `state` is `"applied"`, and
    /// while a check changes the filter. No page or report gets it, and no start goes by it:
    /// that takes a [`FilteredNetwork`].
    #[serde(skip)]
    pub network_id: String,
}

/// The network that the filter was put on when a start asked for it. Every start behind the filter
/// needs one, and only [`LanFence::network_for_deploy`] gives it out. So no start can go by what an
/// earlier check found: the rules can be gone since, or the setting is another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredNetwork(String);

impl FilteredNetwork {
    /// Only for the fence itself, right after it put the filter on the network with this ID.
    pub fn applied(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn id(&self) -> &str {
        &self.0
    }
}

/// Async, cancellable LAN-fence engine trait.
pub trait LanFence: Send + Sync {
    /// Whether this is a stand-in that does nothing. See `crate::not_ready`.
    fn stand_in(&self) -> bool {
        false
    }
    fn status(&self, cancel: CancellationToken) -> BoxFuture<'_, FenceStatus>;
    /// [`Self::status`] with the services that run now, and not those of the last check. It lists
    /// the containers once and changes nothing (Go `requestRecount`).
    fn recount(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<FenceStatus, FirewallError>> {
        Box::pin(async move { Ok(self.status(cancel).await) })
    }
    fn reconcile(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<FenceStatus, FirewallError>>;
    fn enable(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<FenceStatus, FirewallError>>;
    /// The filtered network that a container has to join now, `None` for the default one
    /// of Docker (Go `networkForDeploy`). It asks Docker each time: [`Self::status`] is of the last
    /// check, and after a start there was none yet. `gated` changes only the advice in an error.
    fn network_for_deploy(
        &self,
        gated: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<FilteredNetwork>, FirewallError>>;
    fn guard_fence_gated(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<(), FirewallError>>;
    fn known_egress_ip(&self) -> Option<String>;
    /// Whether the filter is still on `net`, as far as this app knows. Answers without a wait, so
    /// that a start can ask right before it is sent. It says only "no more": whoever starts
    /// something asked [`Self::network_for_deploy`] first.
    fn still_filters(&self, net: &FilteredNetwork) -> bool;
    /// Note that the container `name` was stopped on purpose, so that the guard does not
    /// start it again, or, with `stopped` false, that the user started it. Answers whether
    /// that is new.
    fn mark_stopped(&self, name: &str, stopped: bool) -> Result<bool, FirewallError>;
    /// Try once more to note that the user started `name`, after that failed. A stop noted since,
    /// by anybody, is newer, and then nothing is left to do.
    fn clear_again(&self, name: &str) -> Result<bool, FirewallError> {
        self.mark_stopped(name, false)
    }
}

/// Honest production stub wired until B19c supplies the real LAN-fence implementation.
/// Reports `mode: ""` and `state: "n/a"` so the UI never claims earners are fenced.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnavailableLanFence;

impl LanFence for UnavailableLanFence {
    fn stand_in(&self) -> bool {
        true
    }

    fn status(&self, _cancel: CancellationToken) -> BoxFuture<'_, FenceStatus> {
        Box::pin(async {
            FenceStatus {
                mode: String::new(),
                setting: "auto".to_owned(),
                state: "n/a".to_owned(),
                ..FenceStatus::default()
            }
        })
    }

    fn reconcile(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<FenceStatus, FirewallError>> {
        Box::pin(async { Err(FirewallError::Unsupported("not implemented".to_owned())) })
    }

    fn enable(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<FenceStatus, FirewallError>> {
        Box::pin(async { Err(FirewallError::Unsupported("not implemented".to_owned())) })
    }

    fn network_for_deploy(
        &self,
        _gated: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<FilteredNetwork>, FirewallError>> {
        Box::pin(async { Ok(None) })
    }

    fn guard_fence_gated(
        &self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<(), FirewallError>> {
        Box::pin(async { Err(FirewallError::Unsupported("not implemented".to_owned())) })
    }

    fn known_egress_ip(&self) -> Option<String> {
        None
    }

    fn still_filters(&self, _: &FilteredNetwork) -> bool {
        false
    }

    /// No guard here starts anything.
    fn mark_stopped(&self, _name: &str, _stopped: bool) -> Result<bool, FirewallError> {
        Ok(false)
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    struct FakeLanFenceState {
        status: FenceStatus,
        egress_ip: Option<String>,
        fail_with: Option<FirewallError>,
        calls: Vec<String>,
        stopped: BTreeSet<String>,
        stays_off: bool,
    }

    /// In-memory fake implementation of [`LanFence`].
    pub struct FakeLanFence {
        inner: Mutex<FakeLanFenceState>,
        before_reconcile: Mutex<Option<Hook>>,
    }

    type Hook = Arc<dyn Fn() + Send + Sync>;

    impl Default for FakeLanFence {
        fn default() -> Self {
            Self::new(FenceStatus {
                mode: "on".to_owned(),
                setting: "auto".to_owned(),
                state: "applied".to_owned(),
                backend: "nft".to_owned(),
                network_id: "fence-net-1".to_owned(),
                ..FenceStatus::default()
            })
        }
    }

    impl FakeLanFence {
        pub fn new(status: FenceStatus) -> Self {
            Self {
                inner: Mutex::new(FakeLanFenceState {
                    status,
                    egress_ip: None,
                    fail_with: None,
                    calls: Vec::new(),
                    stopped: BTreeSet::new(),
                    stays_off: false,
                }),
                before_reconcile: Mutex::new(None),
            }
        }

        pub fn set_status(&self, status: FenceStatus) {
            self.inner.lock().unwrap().status = status;
        }

        pub fn set_egress_ip(&self, ip: Option<String>) {
            self.inner.lock().unwrap().egress_ip = ip;
        }

        pub fn set_failure(&self, err: Option<FirewallError>) {
            self.inner.lock().unwrap().fail_with = err;
        }

        /// What happens at each [`LanFence::reconcile`].
        pub fn set_before_reconcile(&self, f: impl Fn() + Send + Sync + 'static) {
            *self.before_reconcile.lock().unwrap() = Some(Arc::new(f));
        }

        /// [`LanFence::enable`] answers, and the filter is not on.
        pub fn refuse_to_become_active(&self) {
            let mut st = self.inner.lock().unwrap();
            st.stays_off = true;
            st.status.state = "failed".to_owned();
        }

        /// The containers noted as stopped on purpose.
        pub fn stopped(&self) -> Vec<String> {
            self.inner.lock().unwrap().stopped.iter().cloned().collect()
        }

        pub fn calls(&self) -> Vec<String> {
            self.inner.lock().unwrap().calls.clone()
        }
    }

    impl LanFence for FakeLanFence {
        fn status(&self, _cancel: CancellationToken) -> BoxFuture<'_, FenceStatus> {
            let st = self.inner.lock().unwrap().status.clone();
            Box::pin(async move { st })
        }

        fn reconcile(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<FenceStatus, FirewallError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(FirewallError::Cancelled);
                }
                // Not under the lock: what happens can ask the fence too.
                let hook = self.before_reconcile.lock().unwrap().clone();
                if let Some(hook) = hook {
                    hook();
                }
                let mut st = self.inner.lock().unwrap();
                st.calls.push("reconcile".to_owned());
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(st.status.clone())
            })
        }

        fn enable(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<FenceStatus, FirewallError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(FirewallError::Cancelled);
                }
                let mut st = self.inner.lock().unwrap();
                st.calls.push("enable".to_owned());
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                if st.stays_off {
                    return Ok(st.status.clone());
                }
                st.status.mode = "on".to_owned();
                st.status.state = "applied".to_owned();
                st.status.network_id = "fence-net-1".to_owned();
                Ok(st.status.clone())
            })
        }

        /// Goes by the status that the test set.
        fn network_for_deploy(
            &self,
            gated: bool,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<Option<FilteredNetwork>, FirewallError>> {
            Box::pin(async move {
                let now = self.status(cancel.clone()).await;
                let refused = |why: &str| {
                    let text = format!("{why}. The running container was not touched");
                    Err(FirewallError::Failed(text))
                };
                match (now.mode.as_str(), now.setting.as_str()) {
                    ("on", _) => match self.reconcile(cancel).await {
                        Ok(s) if s.mode != "on" || s.state != "applied" => refused(&s.error),
                        Ok(s) if gated && s.network_id.is_empty() => refused("no ID"),
                        Ok(s) => Ok(Some(FilteredNetwork::applied(s.network_id))),
                        Err(e) => refused(&e.to_string()),
                    },
                    ("unsupported" | "", "on") => refused("LAN isolation is set to on"),
                    _ => Ok(None),
                }
            })
        }

        fn guard_fence_gated(
            &self,
            cancel: CancellationToken,
        ) -> BoxFuture<'_, Result<(), FirewallError>> {
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err(FirewallError::Cancelled);
                }
                let mut st = self.inner.lock().unwrap();
                st.calls.push("guard_fence_gated".to_owned());
                if let Some(ref err) = st.fail_with {
                    return Err(err.clone());
                }
                Ok(())
            })
        }

        fn known_egress_ip(&self) -> Option<String> {
            self.inner.lock().unwrap().egress_ip.clone()
        }

        fn still_filters(&self, net: &FilteredNetwork) -> bool {
            let st = self.inner.lock().unwrap();
            let id = &st.status.network_id;
            st.status.state == "applied" && !id.is_empty() && id == net.id()
        }

        fn mark_stopped(&self, name: &str, stopped: bool) -> Result<bool, FirewallError> {
            let mut st = self.inner.lock().unwrap();
            if let Some(err) = st.fail_with.clone() {
                // A stop counts all the same, as in the record of the real one.
                if stopped {
                    st.stopped.insert(name.to_owned());
                }
                return Err(err);
            }
            Ok(if stopped {
                st.stopped.insert(name.to_owned())
            } else {
                st.stopped.remove(name)
            })
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::FakeLanFence;
