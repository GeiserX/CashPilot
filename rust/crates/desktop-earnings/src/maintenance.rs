//! Post-collection maintenance step (`DesktopPostCycle`): health sampling,
//! retention purge, and stale fleet sweep.
//!
//! Uses narrow [`ContainerLister`] and [`FleetSweeper`] traits so
//! `desktop-earnings` does not depend on `desktop-services` or `desktop-fleet`.

use crate::{EarningsApp, PostCycle, store};
use cashpilot_desktop_app::traits::ContainerError;
use cashpilot_desktop_app::{BoxFuture, ContainerInfo, ContainerRuntime};
use cashpilot_desktop_runtime::fleet_times::{
    FLEET_OFFLINE_AFTER_MOBILE_SECS, FLEET_OFFLINE_AFTER_SECS, FLEET_REAP_AFTER_SECS,
};
use cashpilot_store_desktop::PurgeError;
use std::collections::BTreeSet;
use std::sync::{Arc, Weak};
use tokio_util::sync::CancellationToken;

/// Lists service slugs whose copy 1 (`instance <= 1`) is currently running
/// (`status == "running"`).
///
/// Implementations must return `Err` when `cancel` fires or listing is
/// incomplete; returning `Ok` with a partial list would record false
/// `health_down` events for running services.
pub trait ContainerLister: Send + Sync {
    fn list_running_copy1_slugs<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<BTreeSet<String>, String>>;
}

type AndPrograms = dyn Fn(&CancellationToken, Result<Vec<ContainerInfo>, String>) -> Result<Vec<ContainerInfo>, String>
    + Send
    + Sync;

/// The containers of the app's own runtime, and the programs that run without it (Go
/// `sampleHealth`, `app.go:2564-2596`).
pub struct RuntimeContainers {
    pub runtime: Arc<dyn ContainerRuntime>,
    /// Puts the programs beside what the runtime answered, which can be that it is missing.
    pub and_programs: Box<AndPrograms>,
}

impl ContainerLister for RuntimeContainers {
    fn list_running_copy1_slugs<'a>(
        &'a self,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<BTreeSet<String>, String>> {
        Box::pin(async move {
            let copies = whole_list(&cancel, self.runtime.list(cancel.clone())).await;
            let copies = (self.and_programs)(&cancel, copies)?;
            Ok(running_first_copies(copies))
        })
    }
}

/// The answer of `list`, unless a stop cut it short: a runtime may then give what it had until
/// that moment.
async fn whole_list(
    cancel: &CancellationToken,
    list: impl Future<Output = Result<Vec<ContainerInfo>, ContainerError>>,
) -> Result<Vec<ContainerInfo>, String> {
    match cancel.run_until_cancelled(list).await {
        Some(listed) if !cancel.is_cancelled() => listed.map_err(|e| e.to_string()),
        _ => Err("the container list was cancelled".to_owned()),
    }
}

/// The first copy is the service's uptime: a second copy or one behind a proxy does not make
/// a stopped service healthy.
fn running_first_copies(copies: Vec<ContainerInfo>) -> BTreeSet<String> {
    copies
        .into_iter()
        .filter(|c| c.status == "running" && c.instance <= 1 && c.proxy_id == 0)
        .map(|c| c.slug)
        .filter(|slug| !slug.is_empty())
        .collect()
}

/// Sweeps stale fleet devices using the canonical offline/reap thresholds,
/// returning `(offlined, reaped)`.
pub trait FleetSweeper: Send + Sync {
    fn sweep_stale_fleet_devices(
        &self,
        offline_after_secs: i64,
        mobile_offline_after_secs: i64,
        reap_after_secs: i64,
    ) -> Result<(u64, u64), String>;
}

/// The shell hands over the sweep of the fleet crate as a closure.
impl<F> FleetSweeper for F
where
    F: Fn(i64, i64, i64) -> Result<(u64, u64), String> + Send + Sync,
{
    fn sweep_stale_fleet_devices(
        &self,
        offline_after_secs: i64,
        mobile_offline_after_secs: i64,
        reap_after_secs: i64,
    ) -> Result<(u64, u64), String> {
        self(
            offline_after_secs,
            mobile_offline_after_secs,
            reap_after_secs,
        )
    }
}

/// Callback invoked when `sweep_fleet` offlines or reaps at least one device
/// (emitting `deployment:changed`).
pub type AnnounceDeploymentsFn = Arc<dyn Fn() + Send + Sync>;

/// Whether a collection deletes what is older than the setting for the history says.
///
/// Off. While a purge holds the database, only a write through
/// `cashpilot_store_desktop::Store::write` waits for it, and one beside it fails. The writers of
/// `desktop-services` in `lifecycle.rs`, `image_updates.rs` and `catalog_ops.rs` do not use it
/// yet. This goes on when every writer does.
pub const PURGE_OLD_DATA: bool = false;

/// Post-collection maintenance hook implementing [`PostCycle`].
///
/// Runs in fixed order:
/// 1. `sample_health`
/// 2. `purge_old_data`, if it is on ([`PURGE_OLD_DATA`])
/// 3. `sweep_fleet`
///
/// A failure in one step is surfaced (or logged for deferred retention) and
/// never aborts subsequent steps. A cancelled cycle starts no further step: the next cycle
/// does them all.
///
/// [`EarningsApp`] owns this hook, so the hook holds it weakly. Once the app is gone,
/// every step ends without doing anything.
pub struct DesktopPostCycle {
    earnings: Weak<EarningsApp>,
    containers: Option<Arc<dyn ContainerLister>>,
    fleet: Option<Arc<dyn FleetSweeper>>,
    announce_deployments: Option<AnnounceDeploymentsFn>,
    purge: bool,
}

impl DesktopPostCycle {
    pub fn new(
        earnings: &Arc<EarningsApp>,
        containers: Option<Arc<dyn ContainerLister>>,
        fleet: Option<Arc<dyn FleetSweeper>>,
        announce_deployments: Option<AnnounceDeploymentsFn>,
    ) -> Self {
        Self {
            earnings: Arc::downgrade(earnings),
            containers,
            fleet,
            announce_deployments,
            purge: PURGE_OLD_DATA,
        }
    }

    /// The same with the purge on, for its own tests.
    #[cfg(any(test, feature = "fakes"))]
    pub fn with_purge(self) -> Self {
        Self {
            purge: true,
            ..self
        }
    }

    /// Record one `health_up` or `health_down` runtime event per deployed service.
    pub async fn sample_health(&self, cancel: CancellationToken) {
        let Some(containers) = &self.containers else {
            return;
        };
        let Some(earnings) = self.earnings.upgrade() else {
            return;
        };
        let deployments = match earnings
            .app()
            .with_store(|s| store::list_deployment_slugs_lenient(s.connection()))
        {
            Ok(Ok(slugs)) => slugs,
            Ok(Err(err)) => {
                eprintln!("health: list deployments: {err}");
                return;
            }
            Err(err) => {
                eprintln!("health: list deployments: {err}");
                return;
            }
        };
        if deployments.is_empty() {
            return;
        }
        let running = match containers.list_running_copy1_slugs(cancel.clone()).await {
            Ok(slugs) => slugs,
            // The app stops, so nobody failed.
            Err(_) if cancel.is_cancelled() => return,
            Err(err) => {
                earnings.app().emit_error("health", &err);
                return;
            }
        };
        for slug in &deployments {
            let event = if running.contains(slug) {
                "health_up"
            } else {
                "health_down"
            };
            match earnings.app().with_store_mut(|s| {
                s.write(|tx| {
                    store::record_event(tx, slug, event, "")?;
                    Ok(())
                })
            }) {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    eprintln!("store: record event {slug}/{event}: {err}");
                }
                Err(err) => {
                    eprintln!("store: record event {slug}/{event}: {err}");
                }
            }
        }
    }

    /// Prune expired earnings and runtime events on a dedicated SQLite
    /// connection off the async thread without holding the app store lock.
    /// Deferred runs, and runs the store was closed for, log only; refusals and other
    /// store errors emit `app:error("store", ...)`.
    pub async fn purge_old_data(&self) {
        let Some(earnings) = self.earnings.upgrade() else {
            return;
        };
        let days = earnings.retention_days();
        let handle = match earnings.app().with_store(|s| s.purge_handle()) {
            Ok(handle) => handle,
            Err(err) => {
                earnings.app().emit_error("store", &err);
                return;
            }
        };
        match tokio::task::spawn_blocking(move || handle.purge_old_data(days)).await {
            Ok(Ok(_)) => {}
            Ok(Err(PurgeError::Deferred(msg))) => {
                eprintln!("store: data retention deferred: {msg}");
            }
            Ok(Err(err @ PurgeError::Closed)) => eprintln!("store: {err}"),
            Ok(Err(err)) => {
                earnings.app().emit_error("store", &err.to_string());
            }
            Err(join_err) => {
                earnings.app().emit_error("store", &join_err.to_string());
            }
        }
    }

    /// Offline silent devices and reap long-dead ones that have no key; emit
    /// `deployment:changed` only when state changed.
    pub fn sweep_fleet(&self) {
        let Some(fleet) = &self.fleet else {
            return;
        };
        let Some(earnings) = self.earnings.upgrade() else {
            return;
        };
        match fleet.sweep_stale_fleet_devices(
            FLEET_OFFLINE_AFTER_SECS,
            FLEET_OFFLINE_AFTER_MOBILE_SECS,
            FLEET_REAP_AFTER_SECS,
        ) {
            Ok((offlined, reaped)) => {
                if (offlined > 0 || reaped > 0)
                    && let Some(announce) = &self.announce_deployments
                {
                    announce();
                }
            }
            Err(err) => {
                earnings.app().emit_error("fleet", &err);
            }
        }
    }
}

impl PostCycle for DesktopPostCycle {
    fn after_collect<'a>(&'a self, cancel: CancellationToken) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return;
            }
            self.sample_health(cancel.clone()).await;
            if cancel.is_cancelled() {
                return;
            }
            if self.purge {
                self.purge_old_data().await;
            }
            if cancel.is_cancelled() {
                return;
            }
            self.sweep_fleet();
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_list_cut_short_is_no_list() {
        let stop = CancellationToken::new();
        assert_eq!(
            whole_list(&stop, async { Ok(Vec::new()) }).await,
            Ok(Vec::new())
        );
        let cut_short = async {
            stop.cancel();
            Ok(vec![ContainerInfo::default()])
        };
        assert!(whole_list(&stop, cut_short).await.is_err());
        // Nor does a stop wait for a runtime that never answers.
        assert!(whole_list(&stop, std::future::pending()).await.is_err());
    }

    #[test]
    fn only_a_running_first_copy_counts_as_up() {
        let copy = |slug: &str, status: &str, instance, proxy_id| ContainerInfo {
            slug: slug.into(),
            status: status.into(),
            instance,
            proxy_id,
            ..ContainerInfo::default()
        };
        let running = running_first_copies(vec![
            copy("up", "running", 1, 0),
            copy("stopped", "exited", 1, 0),
            copy("stopped", "running", 2, 0),
            copy("proxied", "running", 1, 7),
            copy("", "running", 1, 0),
        ]);
        assert_eq!(running, BTreeSet::from(["up".to_owned()]));
    }
}
