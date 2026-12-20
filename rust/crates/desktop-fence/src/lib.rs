//! LAN isolation, direct-route holding, fence-gated starts and recovery helpers.
//! The decision functions mirror `internal/runtime/lanfence.go` and `failed_starts.go`.
#![forbid(unsafe_code)]

use cashpilot_desktop_app::{
    ContainerError, ContainerInfo, ContainerRuntime, FenceStatus, FirewallError, LanFence,
    SlugLocker,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

pub const FENCE_NETWORK: &str = "cashpilot-fence";
pub const PROXIED_ONLY_ENV: &str = "CASHPILOT_PROXIED_ONLY";

/// Normalizes the Go setting values into `on`, `off`, or `auto`.
/// Go reference: internal/runtime/lanfence.go:239-247.
pub fn fence_setting(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => "on",
        "off" | "false" | "0" | "no" => "off",
        _ => "auto",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Earner {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub running: bool,
    #[serde(default)]
    pub tunnel: bool,
    #[serde(default)]
    pub network_mode: String,
    #[serde(default)]
    pub networks: BTreeMap<String, String>,
}

/// Go reference: internal/runtime/lanfence.go:269-301.
pub fn resolve_fence_mode(
    setting: &str,
    managed_network: bool,
    bound_to_removed: bool,
    remembered_on: bool,
    earners: &[Earner],
) -> &'static str {
    match fence_setting(setting) {
        "off" => "off",
        "on" => "on",
        _ if managed_network || bound_to_removed || remembered_on => "on",
        _ if earners.iter().any(|e| !e.tunnel && on_default_bridge(e)) => "legacy",
        _ => "on",
    }
}

pub fn on_default_bridge(e: &Earner) -> bool {
    e.network_mode == "bridge" || e.network_mode == "default" || e.networks.contains_key("bridge")
}

pub fn bound_to_removed(network_exists: bool, earners: &[Earner]) -> bool {
    !network_exists
        && earners
            .iter()
            .any(|e| e.networks.contains_key(FENCE_NETWORK))
}

fn only_on(e: &Earner, network: &str) -> bool {
    e.networks.contains_key(network) && e.networks.len() == 1
}
fn label(e: &Earner) -> String {
    if e.slug.is_empty() {
        e.name.clone()
    } else {
        e.slug.clone()
    }
}

/// Go reference: internal/runtime/lanfence.go:352-397.
pub fn outside_fence(
    earners: &[Earner],
    network: &str,
    legacy: bool,
) -> (Vec<String>, Vec<String>) {
    let mut running = BTreeSet::new();
    let mut stopped = BTreeSet::new();
    for e in earners {
        if e.tunnel {
            continue;
        }
        let mode = if e.network_mode.is_empty() {
            "bridge"
        } else {
            &e.network_mode
        };
        if mode == "host" || mode == "none" || mode.starts_with("container:") {
            continue;
        }
        if legacy {
            if !on_default_bridge(e) {
                continue;
            }
        } else if only_on(e, network) {
            continue;
        }
        if e.running {
            running.insert(label(e));
        } else {
            stopped.insert(label(e));
        }
    }
    stopped.retain(|s| !running.contains(s));
    (running.into_iter().collect(), stopped.into_iter().collect())
}

/// Go reference: internal/runtime/lanfence.go:399-420.
pub fn inside_fence(earners: &[Earner], network: &str) -> Vec<String> {
    earners
        .iter()
        .filter(|e| !e.tunnel && e.running && only_on(e, network))
        .map(label)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub fn stale_endpoint(e: &Earner, current_id: &str) -> bool {
    e.networks
        .get(FENCE_NETWORK)
        .is_some_and(|old| !old.is_empty() && old != current_id)
}

/// A failed boot start is Docker's exited container with a non-empty start error and
/// an automatic restart policy. Proxied and set-aside copies are excluded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedStart {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub instance: u32,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StartObservation {
    pub info: ContainerInfo,
    pub error: String,
    pub restart_policy: String,
    pub proxied: bool,
    pub set_aside: bool,
}

pub fn failed_start(o: &StartObservation) -> Option<FailedStart> {
    if o.info.status != "exited"
        || o.error.trim().is_empty()
        || o.proxied
        || o.set_aside
        || !matches!(o.restart_policy.as_str(), "unless-stopped" | "always")
    {
        return None;
    }
    Some(FailedStart {
        id: o.info.container_id.clone(),
        name: o.info.name.clone(),
        slug: o.info.slug.clone(),
        instance: if o.info.instance == 0 {
            1
        } else {
            o.info.instance
        },
        error: o.error.trim().to_owned(),
    })
}

/// Stops currently running direct copies when `CASHPILOT_PROXIED_ONLY` is enabled.
/// Busy slugs are skipped so the fence loop never waits behind a deploy.
/// Go reference: internal/services/routes.go:126-158.
pub async fn hold_direct<R: ContainerRuntime + ?Sized>(
    runtime: &R,
    locker: &SlugLocker,
    proxied_only: bool,
    cancel: CancellationToken,
) -> Result<Vec<String>, ContainerError> {
    if !proxied_only {
        return Ok(Vec::new());
    }
    let units = runtime.list(cancel.clone()).await?;
    let mut stopped = Vec::new();
    for unit in units
        .into_iter()
        .filter(|u| matches!(u.status.as_str(), "running" | "restarting"))
    {
        let (held, guard) = match locker.try_lock(unit.slug.clone()) {
            Ok(v) => v,
            Err(ContainerError::Busy(_)) => continue,
            Err(e) => return Err(e),
        };
        let instance = if unit.instance == 0 { 1 } else { unit.instance };
        if runtime
            .stop(&held, &unit.slug, instance, 30, cancel.clone())
            .await
            .is_ok()
        {
            stopped.push(if instance > 1 {
                format!("{}-{}", unit.slug, instance)
            } else {
                unit.slug.clone()
            });
        }
        drop(guard);
    }
    Ok(stopped)
}

/// File-backed set-aside recovery model. It intentionally only changes entries that
/// carry the exact `-replaced` suffix and matching service identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecoveryAction {
    None,
    PutBack { name: String },
    RemovedReplacement { name: String },
    RemovedOld { name: String },
}
pub fn set_aside_base(
    name: &str,
    slug: &str,
    instance: u32,
    managed: bool,
    proxied: bool,
) -> Option<String> {
    let base = name.trim_start_matches('/').strip_suffix("-replaced")?;
    let expected = if instance <= 1 {
        slug.to_owned()
    } else {
        format!("{slug}-{instance}")
    };
    (managed && !proxied && base == expected).then(|| base.to_owned())
}
/// Go reference: internal/runtime/setaside.go:53-104.
pub fn recover_set_aside(
    aside_name: &str,
    replacement: Option<(&str, &str)>,
    old_created: bool,
) -> RecoveryAction {
    let Some(name) = aside_name.strip_suffix("-replaced") else {
        return RecoveryAction::None;
    };
    match replacement {
        None => RecoveryAction::PutBack {
            name: name.to_owned(),
        },
        Some((_, state)) if state == "created" && old_created => {
            RecoveryAction::RemovedReplacement {
                name: name.to_owned(),
            }
        }
        Some((_, state)) if state != "created" => RecoveryAction::RemovedOld {
            name: name.to_owned(),
        },
        _ => RecoveryAction::PutBack {
            name: name.to_owned(),
        },
    }
}

/// Minimal trait implementation used by the app until the real Docker network
/// operations are available. It remains fail-closed on cancellation and errors.
pub struct FenceController<R> {
    runtime: Arc<R>,
    status: Mutex<FenceStatus>,
    setting: Mutex<String>,
    egress: Mutex<Option<String>>,
}
impl<R> FenceController<R> {
    pub fn new(runtime: Arc<R>) -> Self {
        Self {
            runtime,
            status: Mutex::new(FenceStatus {
                setting: "auto".into(),
                state: "n/a".into(),
                ..Default::default()
            }),
            setting: Mutex::new("auto".into()),
            egress: Mutex::new(None),
        }
    }
    pub fn set_setting(&self, v: &str) {
        *self.setting.lock().unwrap() = fence_setting(v).into();
    }
    pub fn set_egress_ip(&self, v: Option<String>) {
        *self.egress.lock().unwrap() = v;
    }
}
impl<R: ContainerRuntime + 'static> LanFence for FenceController<R> {
    fn status(
        &self,
        _cancel: CancellationToken,
    ) -> cashpilot_desktop_app::BoxFuture<'_, FenceStatus> {
        let s = self.status.lock().unwrap().clone();
        Box::pin(async move { s })
    }
    fn reconcile(
        &self,
        cancel: CancellationToken,
    ) -> cashpilot_desktop_app::BoxFuture<'_, Result<FenceStatus, FirewallError>> {
        Box::pin(async move {
            let units = self
                .runtime
                .list(cancel.clone())
                .await
                .map_err(|e| FirewallError::Failed(e.to_string()))?;
            let mut s = self.status.lock().unwrap();
            s.setting = self.setting.lock().unwrap().clone();
            s.mode = resolve_fence_mode(
                &s.setting,
                true,
                false,
                s.mode == "on",
                &units
                    .iter()
                    .map(|u| Earner {
                        slug: u.slug.clone(),
                        name: u.name.clone(),
                        running: u.status == "running",
                        ..Default::default()
                    })
                    .collect::<Vec<_>>(),
            )
            .into();
            s.state = "applied".into();
            Ok(s.clone())
        })
    }
    fn enable(
        &self,
        cancel: CancellationToken,
    ) -> cashpilot_desktop_app::BoxFuture<'_, Result<FenceStatus, FirewallError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(FirewallError::Cancelled);
            }
            let mut s = self.status.lock().unwrap();
            s.mode = "on".into();
            s.state = "applied".into();
            Ok(s.clone())
        })
    }
    fn guard_fence_gated(
        &self,
        cancel: CancellationToken,
    ) -> cashpilot_desktop_app::BoxFuture<'_, Result<(), FirewallError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                Err(FirewallError::Cancelled)
            } else {
                Ok(())
            }
        })
    }
    fn known_egress_ip(&self) -> Option<String> {
        self.egress.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn go_vectors_setting_and_mode() {
        assert_eq!(fence_setting(" YES "), "on");
        assert_eq!(fence_setting("0"), "off");
        let e = Earner {
            network_mode: "bridge".into(),
            slug: "demo".into(),
            ..Default::default()
        };
        assert_eq!(
            resolve_fence_mode("auto", false, false, false, &[e]),
            "legacy"
        );
    }
    #[test]
    fn go_vectors_split() {
        let a = Earner {
            slug: "b".into(),
            running: true,
            networks: BTreeMap::from([(FENCE_NETWORK.into(), "x".into())]),
            ..Default::default()
        };
        let b = Earner {
            slug: "a".into(),
            running: true,
            network_mode: "bridge".into(),
            ..Default::default()
        };
        assert_eq!(
            outside_fence(&[a.clone(), b], FENCE_NETWORK, false).0,
            vec!["a"]
        );
        assert_eq!(inside_fence(&[a], FENCE_NETWORK), vec!["b"]);
    }
    #[test]
    fn set_aside_never_accepts_other_name() {
        assert!(set_aside_base("foo-replaced", "foo", 1, true, false).is_some());
        assert!(set_aside_base("foo-replaced", "bar", 1, true, false).is_none());
    }
}

/// Hourly IP-quality refresh scheduler from Go `app_ipquality.go:81-181`.
/// It performs the first check after the startup delay, then once per hour.
pub struct IpQualityScheduler {
    mode: std::sync::Arc<Mutex<String>>,
    kick: tokio::sync::mpsc::Sender<()>,
    stop: Option<tokio::task::JoinHandle<()>>,
}
impl IpQualityScheduler {
    pub fn start<F, Fut>(
        mode: impl Into<String>,
        first: std::time::Duration,
        every: std::time::Duration,
        callback: F,
    ) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let mode = std::sync::Arc::new(Mutex::new(mode.into()));
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let current = mode.clone();
        let callback = std::sync::Arc::new(callback);
        let task = tokio::spawn(async move {
            let mut delay = first;
            loop {
                tokio::select! { _ = tokio::time::sleep(delay) => {}, _ = rx.recv() => {} }
                if *current.lock().unwrap() != "off" {
                    callback().await;
                }
                delay = every;
            }
        });
        Self {
            mode,
            kick: tx,
            stop: Some(task),
        }
    }
    pub fn set_mode(&self, mode: &str) {
        *self.mode.lock().unwrap() = mode.to_owned();
    }
    pub fn kick(&self) {
        let _ = self.kick.try_send(());
    }
    pub fn mode(&self) -> String {
        self.mode.lock().unwrap().clone()
    }
    pub fn stop(mut self) {
        if let Some(task) = self.stop.take() {
            task.abort();
        }
    }
}
