//! What the screens show about the containers of this computer beside their rows: the copies, how
//! many may run, what differs from the catalog, and whether each service does its work (Go
//! `App.GetAppState`, `health_producer.go`). The look at the logs also restarts what is stuck.

use crate::Desktop;
use crate::docker::LiveDocker;
use cashpilot_desktop_app::i18n;
use cashpilot_desktop_app::state::{AppState, ServiceCopy};
use cashpilot_desktop_app::{
    BoxFuture, ContainerInfo, DesktopApp, DirectStart, FenceStatus, FilteredNetwork, RouteError,
};
use cashpilot_desktop_fence::reconcile::GuardJobs;
use cashpilot_desktop_health::{
    CONTAINER_RESTARTING, CatalogServiceLookup, Deployed, DirectCopy, DockerHealthAdapter,
    HealthSignal, NATIVE_RUNTIME, Report, RestartPolicy, RunFacts, ServiceLookup, WindowCache,
    check_copies, collect, health_scores, other_copies, same_container,
};
use cashpilot_desktop_services::ServiceManager;
use cashpilot_desktop_services::scaling::scaling_limit;
use cashpilot_docker_engine::{ContainerShape, FENCE_NETWORK};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use tokio_util::sync::CancellationToken;

/// A Docker that hangs costs what it would have said, never the window.
const LOOK_LIMIT: Duration = Duration::from_secs(3);
/// Each container is read for this one.
const DRIFT_LIMIT: Duration = Duration::from_secs(5);
/// Over how many days the reputation of a service counts.
const SCORE_DAYS: i32 = 7;

type Copies = BTreeMap<String, Vec<ContainerInfo>>;
type Drift = BTreeMap<String, Vec<String>>;

/// What the dashboard keeps between two looks.
pub(crate) struct Dashboard {
    docker: LiveDocker,
    health: Arc<DockerHealthAdapter>,
    lookup: Signals,
    windows: WindowCache,
    /// Copies 2 and up of each service, as Docker said last.
    copies: Mutex<Copies>,
}

impl Dashboard {
    pub fn new(app: &Arc<DesktopApp>, docker: &LiveDocker) -> Self {
        let catalog = docker.catalog.shared_catalog();
        let health = DockerHealthAdapter::new(
            Arc::new(docker.engine.clone()),
            Arc::new(app.slug_locker().clone()),
            Some(Arc::clone(&catalog)),
            Some(Arc::clone(app)),
        );
        Self {
            docker: docker.clone(),
            health: Arc::new(health.with_policy(Arc::new(Restarts(docker.clone())))),
            lookup: Signals {
                docker: docker.clone(),
                catalog: CatalogServiceLookup::new(catalog),
            },
            windows: WindowCache::new().with_stop(app.cancellation_token()),
            copies: Mutex::default(),
        }
    }

    /// The user stops copy `n` of `slug`. A restart that an earlier look asked for does not undo
    /// that.
    pub fn stopped_by_user(&self, slug: &str, n: u32) {
        self.health.note_owner_stop(slug, n, 0, SystemTime::now());
    }

    async fn facts(&self, cancel: &CancellationToken) -> Vec<RunFacts> {
        let read = tokio::time::timeout(LOOK_LIMIT, self.health.run_facts(cancel)).await;
        read.ok().and_then(Result::ok).unwrap_or_default()
    }

    /// The copies now. Without an answer it is what Docker said last.
    async fn copies_now(&self, cancel: &CancellationToken) -> Copies {
        use cashpilot_desktop_app::ContainerRuntime;
        let read = self.docker.engine.list(cancel.clone());
        let read = tokio::time::timeout(LOOK_LIMIT, read).await;
        let mut kept = self.copies.lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(Ok(all)) = read {
            let mut now = Copies::new();
            for c in all.into_iter().filter(|c| c.instance > 1) {
                now.entry(c.slug.clone()).or_default().push(c);
            }
            *kept = now;
        }
        kept.clone()
    }

    /// The LAN fence with the services that run now. `None` without an answer: then the line
    /// about it stays as the last check left it.
    async fn fence(&self, cancel: &CancellationToken) -> Option<FenceStatus> {
        let app = self.docker.app().ok()?;
        let read = app.engines().lan_fence.recount(cancel.clone());
        tokio::time::timeout(LOOK_LIMIT, read).await.ok()?.ok()
    }

    /// What each container was made with, and `None` when that cannot be told: then nothing is
    /// said to differ.
    async fn shapes(&self, cancel: &CancellationToken) -> Option<Vec<ContainerShape>> {
        let read = self.docker.engine.container_shapes(cancel.clone());
        tokio::time::timeout(DRIFT_LIMIT, read).await.ok()?.ok()
    }
}

/// The signals of the catalog. A service that its provider ended is not restarted by itself: what
/// still runs there is the user's to start or to remove.
struct Signals {
    docker: LiveDocker,
    catalog: CatalogServiceLookup,
}

impl ServiceLookup for Signals {
    fn signals(&self, slug: &str) -> Option<Vec<HealthSignal>> {
        let mut signals = self.catalog.signals(slug)?;
        let may = self.docker.app().is_ok_and(|app| !app.discontinued(slug));
        for signal in &mut signals {
            signal.restart &= may;
        }
        Some(signals)
    }
}

/// When the health check may restart a container by itself.
struct Restarts(LiveDocker);

impl DirectStart for Restarts {
    fn direct_start_allowed(&self, slug: &str, leaving: Option<i64>) -> Result<(), RouteError> {
        self.0.direct_start_allowed(slug, leaving)
    }
}

impl RestartPolicy for Restarts {
    fn network_for_start<'a>(
        &'a self,
        slug: &'a str,
        name: &'a str,
        labels: &'a BTreeMap<String, String>,
    ) -> BoxFuture<'a, Result<Option<FilteredNetwork>, String>> {
        Box::pin(self.0.network_for_start(slug, name, labels))
    }

    fn still_behind(&self, copy: &DirectCopy<'_>, net: &FilteredNetwork) -> Result<(), String> {
        let app = self.0.app()?;
        let on: Vec<_> = copy.networks.iter().collect();
        match on.as_slice() {
            [(name, at)]
                if *name == FENCE_NETWORK
                    && !at.is_empty()
                    && *at == net.id()
                    && app.engines().lan_fence.still_filters(net) =>
            {
                Ok(())
            }
            _ => Err(i18n::say(
                "go.runtime.fence.notFiltered",
                &[("network", FENCE_NETWORK)],
            )),
        }
    }

    /// This app does not read the use of a proxy yet, so nobody knows here whether its limit is
    /// reached. No such copy is given to the check either.
    fn proxied_restart_allowed(&self, slug: &str, _: i64) -> Result<(), String> {
        Err(format!("the use of the proxy of {slug} is not known"))
    }
}

/// The rows as the health check judges them (Go `deployedNow`): what Docker says now about the
/// container that a row names beats the row. A row that says "restarting" without such an answer is
/// unknown: a refresh saw that in passing, which does not prove a loop now.
fn deployed_now(state: &AppState, facts: Vec<RunFacts>) -> Vec<Deployed> {
    let rows = state.deployments.iter();
    rows.map(|row| {
        let of_row = |f: &&RunFacts| {
            f.slug == row.slug && same_container(&f.container_id, &row.container_id)
        };
        let run = facts.iter().find(of_row).cloned();
        let status = match &run {
            Some(run) if !run.status.is_empty() => run.status.clone(),
            None if row.runtime != NATIVE_RUNTIME && row.status == CONTAINER_RESTARTING => {
                String::new()
            }
            _ => row.status.clone(),
        };
        Deployed {
            slug: row.slug.clone(),
            container_state: status,
            runtime: row.runtime.clone(),
            container_id: row.container_id.clone(),
            run,
        }
    })
    .collect()
}

fn values<T: serde::Serialize>(
    all: impl IntoIterator<Item = (String, T)>,
) -> Result<BTreeMap<String, Value>, String> {
    let one = |(slug, v)| serde_json::to_value(v).map(|v| (slug, v));
    let all: Result<_, serde_json::Error> = all.into_iter().map(one).collect();
    all.map_err(|e| e.to_string())
}

/// The copies as the window shows them, with what `services` read last of what they use.
fn shown(copies: Copies, services: &ServiceManager) -> BTreeMap<String, Vec<ServiceCopy>> {
    let one = |c: ContainerInfo| {
        let (cpu_percent, memory_mb) = match c.status.as_str() {
            "running" => services.usage_of_copy(&c.container_id),
            _ => (None, None),
        };
        ServiceCopy {
            slug: c.slug,
            container_id: c.container_id,
            name: c.name,
            image: c.image,
            status: c.status,
            cpu_percent,
            memory_mb,
            instance: c.instance,
        }
    };
    let all = copies.into_iter();
    all.map(|(slug, copies)| (slug, copies.into_iter().map(one).collect()))
        .collect()
}

/// What the store and the settings say, for a thread that may wait.
fn of_store(
    app: &DesktopApp,
    services: &ServiceManager,
    shapes: Option<Vec<ContainerShape>>,
) -> Result<(BTreeMap<String, Value>, Drift), String> {
    let scores = app.with_store(|store| health_scores(store, SCORE_DAYS))?;
    let scores = values(scores.map_err(|e| e.to_string())?)?;
    let drift = shapes.map(|shapes| services.container_drift_for_shapes(&shapes));
    Ok((scores, drift.transpose()?.unwrap_or_default()))
}

impl Desktop {
    /// Fill `copies`, `scaling`, `drift`, `health` and `producer_states` of `state`, whose rows
    /// are there. Each row and the line about the LAN fence then say what Docker says now.
    pub async fn fill_dashboard(&self, state: &mut AppState) -> Result<(), String> {
        self.app.ready()?;
        let board = &self.parts.dashboard;
        let cancel = self.app.cancellation_token();
        let locale = self.app.active_locale().unwrap_or_else(i18n::current);
        let judged = async {
            let (facts, copies) = tokio::join!(board.facts(&cancel), board.copies_now(&cancel));
            let others = other_copies(&copies, &[]);
            let health = &board.health;
            check_copies(
                &board.windows,
                Some(Arc::clone(health) as _),
                Some(Arc::clone(health) as _),
                Some(&board.lookup),
                &others,
                &locale,
            );
            let deployed = deployed_now(state, facts);
            let reports: BTreeMap<String, Report> = collect(
                &board.windows,
                Some(Arc::clone(health) as _),
                Some(Arc::clone(health) as _),
                Some(Arc::clone(health) as _),
                Some(Arc::clone(health) as _),
                Some(Arc::clone(health) as _),
                Some(&board.lookup),
                &deployed,
                &locale,
                cancel.clone(),
            )
            .await;
            (copies, deployed, reports)
        };
        let ((copies, deployed, reports), shapes, fence) =
            tokio::join!(judged, board.shapes(&cancel), board.fence(&cancel));
        if fence.is_some() {
            state.isolation = fence;
        }

        let (app, services) = (Arc::clone(&self.app), Arc::clone(&self.services));
        let read = tokio::task::spawn_blocking(move || of_store(&app, &services, shapes));
        let (health, drift) = read.await.map_err(|e| e.to_string())??;
        for (row, now) in state.deployments.iter_mut().zip(deployed) {
            row.status = now.container_state;
        }
        self.app.fill_usage(&mut state.deployments);
        let visible = board.docker.catalog.list_visible();
        state.scaling = values(visible.iter().map(|s| (s.slug.clone(), scaling_limit(s))))?;
        state.producer_states = values(reports)?;
        state.copies = shown(copies, &self.services);
        state.health = health;
        state.drift = drift;
        Ok(())
    }

    /// Try again now what Docker could not start by itself. The guard of the fence does it too.
    pub async fn retry_failed_starts(&self) {
        let cancel = self.app.cancellation_token();
        self.parts.jobs.start_failed_starts(cancel).await;
    }

    /// Wait for the looks at the logs that run now, and the restarts they ask for.
    pub async fn wait_for_checks(&self) {
        self.parts.dashboard.windows.wait_all().await;
    }
}
