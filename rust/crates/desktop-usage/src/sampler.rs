//! D02 (`get_usage`) and D03 (5-minute usage sampler loop).
//!
//! Ported from Go `usage_sampler.go:16-98`.

use crate::store::{purge_usage, record_usage, usage_hours};
use crate::usage::{UsageView, build, fold, since};
use cashpilot_desktop_app::{ContainerInfo, DesktopApp};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// How often the usage sampler records a reading of every unit (`usage_sampler.go:16`).
pub const USAGE_SAMPLE_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Optional hook invoked after a usage sample is recorded (mirrors `a.checkStalls`
/// at `usage_sampler.go:73`).
pub type StallHook = Arc<dyn Fn(&[ContainerInfo], i64) + Send + Sync>;

/// Optional extra unit reader appended to `ContainerRuntime::list` (mirrors
/// `withProxiedUnits` at `usage_sampler.go:33`).
pub type ExtraUnitsReader = Arc<
    dyn Fn(CancellationToken) -> cashpilot_desktop_app::BoxFuture<'static, Vec<ContainerInfo>>
        + Send
        + Sync,
>;

/// Return current Unix timestamp in seconds with sub-second precision.
pub fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// D02: `GetUsage` binding (`usage_sampler.go:81-98`).
///
/// Reads hourly usage rows from `app`'s store for the window ending at `now_unix`,
/// builds the `UsageView`, and populates each container's `service` display name
/// from `app.engines().catalog` (falling back to its `slug`).
pub fn get_usage_at(
    app: &DesktopApp,
    days: i32,
    container: &str,
    now_unix: i64,
) -> Result<UsageView, String> {
    app.ready()?;
    let rows = app
        .with_store(|store| usage_hours(store, since(days, now_unix)))?
        .map_err(|e| e.to_string())?;
    let mut view = build(&rows, days, container, now_unix);
    let catalog_names: HashMap<String, String> = app
        .engines()
        .catalog
        .entries()
        .into_iter()
        .filter(|e| !e.name.is_empty())
        .map(|e| (e.slug, e.name))
        .collect();
    for c in &mut view.containers {
        c.service = catalog_names
            .get(&c.slug)
            .cloned()
            .unwrap_or_else(|| c.slug.clone());
    }
    Ok(view)
}

/// D02: `GetUsage` at wall-clock `SystemTime::now()` (`usage_sampler.go:81-98`).
pub fn get_usage(app: &DesktopApp, days: i32, container: &str) -> Result<UsageView, String> {
    get_usage_at(app, days, container, now_unix_f64().floor() as i64)
}

/// Take one usage reading of every unit, fold it into `usage_hourly`, run optional
/// stall checks, and purge expired rows (`usage_sampler.go:61-77`).
///
/// A runtime that cannot be listed (or a cancelled token) records nothing: that hour
/// is a gap in the graphs, never a zero.
pub async fn sample_usage_once(
    app: &DesktopApp,
    extra_units: Option<&ExtraUnitsReader>,
    stall_hook: Option<&StallHook>,
    cancel: CancellationToken,
    now_secs: f64,
) {
    let Ok(mut infos) = app.engines().runtime.list(cancel.clone()).await else {
        return;
    };
    if cancel.is_cancelled() {
        return;
    }
    if let Some(reader) = extra_units {
        let extra = reader(cancel.clone()).await;
        if cancel.is_cancelled() {
            return;
        }
        infos.extend(extra);
    }

    let record_res = app
        .with_store_mut(|store| record_usage(store, |baselines| fold(&infos, baselines, now_secs)));
    match record_res {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            app.emit_error("usage", &err.to_string());
            return;
        }
        Err(err) => {
            app.emit_error("usage", &err);
            return;
        }
    }

    let now_unix = now_secs.floor() as i64;
    if let Some(hook) = stall_hook {
        hook(&infos, now_unix);
    }

    let purge_res = app.with_store_mut(|store| purge_usage(store, now_unix));
    match purge_res {
        Ok(Ok(())) => {}
        Ok(Err(err)) => app.emit_error("usage", &err.to_string()),
        Err(err) => app.emit_error("usage", &err),
    }
}

/// D03: Handle to the running 5-minute usage sampler task (`usage_sampler.go:23-56`).
pub struct UsageSampler {
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl UsageSampler {
    /// Start the 5-minute usage sampler loop (`usage_sampler.go:23-47`).
    /// Samples once immediately, then every [`USAGE_SAMPLE_INTERVAL`].
    pub fn start(
        app: Arc<DesktopApp>,
        parent_cancel: CancellationToken,
        extra_units: Option<ExtraUnitsReader>,
        stall_hook: Option<StallHook>,
    ) -> Self {
        Self::start_with_interval(
            app,
            parent_cancel,
            USAGE_SAMPLE_INTERVAL,
            extra_units,
            stall_hook,
        )
    }

    /// Start with a custom interval (for deterministic tests).
    pub fn start_with_interval(
        app: Arc<DesktopApp>,
        parent_cancel: CancellationToken,
        interval: Duration,
        extra_units: Option<ExtraUnitsReader>,
        stall_hook: Option<StallHook>,
    ) -> Self {
        let cancel = parent_cancel.child_token();
        let loop_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            // First tick fires immediately; consume it so the loop matches Go's
            // sample-then-wait-on-ticker structure (`usage_sampler.go:38-45`).
            ticker.tick().await;
            loop {
                sample_usage_once(
                    &app,
                    extra_units.as_ref(),
                    stall_hook.as_ref(),
                    loop_cancel.clone(),
                    now_unix_f64(),
                )
                .await;
                tokio::select! {
                    _ = loop_cancel.cancelled() => return,
                    _ = ticker.tick() => {}
                }
            }
        });
        Self { cancel, task }
    }

    /// Stop the loop and wait for it to finish so `Shutdown` never closes the store
    /// mid-write (`usage_sampler.go:51-56`).
    pub async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}
