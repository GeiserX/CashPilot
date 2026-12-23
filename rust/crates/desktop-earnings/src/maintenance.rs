//! Post-collection maintenance step (`DesktopPostCycle`): health sampling,
//! retention purge, and stale fleet sweep.
//!
//! Uses narrow [`ContainerLister`] and [`FleetSweeper`] traits so
//! `desktop-earnings` does not depend on `desktop-services` or `desktop-fleet`.

use crate::{EarningsApp, PostCycle, store};
use cashpilot_desktop_app::BoxFuture;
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

/// Callback invoked when `sweep_fleet` offlines or reaps at least one device
/// (emitting `deployment:changed`).
pub type AnnounceDeploymentsFn = Arc<dyn Fn() + Send + Sync>;

/// Post-collection maintenance hook implementing [`PostCycle`].
///
/// Runs in fixed order:
/// 1. `sample_health`
/// 2. `purge_old_data`
/// 3. `sweep_fleet`
///
/// A failure in one step is surfaced (or logged for deferred retention) and
/// never aborts subsequent steps.
///
/// [`EarningsApp`] owns this hook, so the hook holds it weakly. Once the app is gone,
/// every step ends without doing anything.
pub struct DesktopPostCycle {
    earnings: Weak<EarningsApp>,
    containers: Option<Arc<dyn ContainerLister>>,
    fleet: Option<Arc<dyn FleetSweeper>>,
    announce_deployments: Option<AnnounceDeploymentsFn>,
}

impl DesktopPostCycle {
    pub fn new(
        earnings: Arc<EarningsApp>,
        containers: Option<Arc<dyn ContainerLister>>,
        fleet: Option<Arc<dyn FleetSweeper>>,
        announce_deployments: Option<AnnounceDeploymentsFn>,
    ) -> Self {
        Self {
            earnings: Arc::downgrade(&earnings),
            containers,
            fleet,
            announce_deployments,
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
        let running = match containers.list_running_copy1_slugs(cancel).await {
            Ok(slugs) => slugs,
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
            self.sample_health(cancel).await;
            self.purge_old_data().await;
            self.sweep_fleet();
        })
    }
}
