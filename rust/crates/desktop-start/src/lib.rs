//! The start of the Desktop app with its real parts. The window calls it, and the background
//! helper will: neither connects a part or a loop itself.
//!
//! Everything that changes a service has the one locker of the app, everything that changes the
//! LAN fence its one lock, and everything reads the same notes about deploys that did not finish.
#![forbid(unsafe_code)]

pub mod activity;
mod dashboard;
pub mod deploy;
mod docker;
pub mod earnings;
mod fence;
pub mod fleet;
pub mod helper;
mod history;
mod images;
pub mod ip_checks;
mod jobs;
pub mod native;
pub mod program;
pub mod unread;
mod usage;
mod user;

use activity::{ActivityParts, ActivityService};
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{
    AllDeploys, CatalogProvider, DesktopApp, Engines, EventSink, HiddenTexts, StartupOptions,
};
use cashpilot_desktop_earnings::{EarningsApp, EarningsLink, LiveEarningsCatalog, ServiceMeta};
use cashpilot_desktop_fence::failed_starts::FailedStartRetrier;
use cashpilot_desktop_fence::gated::{FENCE_GUARD, GatedStarts};
use cashpilot_desktop_fence::reconcile::{Reconciler, run_fence};
use cashpilot_desktop_fence::setaside::{FenceLock, FenceLocks, SetAside, SetAsides};
use cashpilot_desktop_firewall::OsFirewall;
use cashpilot_desktop_runtime::turn::WorkTurn;
use cashpilot_desktop_services::catalog_view::shipped;
use cashpilot_desktop_services::{DesktopCatalogProvider, ServiceManager};
use cashpilot_desktop_usage::USAGE_SAMPLE_INTERVAL;
use cashpilot_docker_engine::{DockerEngine, OneEngine};
use dashboard::Dashboard;
use deploy::Deploys;
use docker::LiveDocker;
use earnings::Providers;
pub use fence::EgressLookup;
use fence::{LiveFence, public_ip_now};
use fleet::{Fleet, FleetParts};
use ip_checks::IpChecks;
use jobs::LiveJobs;
use native::{Native, NativeParts};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};

/// The names of Go 2.x, in the data folder: what the user stopped and what did not finish there
/// still counts here.
const STOPPED_FILE: &str = "fence_gated_stopped";
const SETTLING_DIR: &str = "image_update_settling";
/// Which containers do not start by themselves because only proxies may be used.
const HOLDS_DIR: &str = "direct_holds";

pub(crate) fn custom_service_meta(slug: &str, name: &str) -> ServiceMeta {
    ServiceMeta {
        slug: slug.to_owned(),
        name: name.to_owned(),
        status: "active".to_owned(),
        custom: true,
        ..Default::default()
    }
}

/// Serializes reading the user's custom services and updating `earnings_catalog` so a concurrent
/// save, delete or `state_of` refresh cannot write a stale list over a newer change.
pub(crate) struct OwnSync {
    app: Arc<DesktopApp>,
    services: Arc<ServiceManager>,
    earnings_catalog: Arc<LiveEarningsCatalog>,
    lock: Mutex<()>,
}

impl OwnSync {
    fn new(
        app: Arc<DesktopApp>,
        services: Arc<ServiceManager>,
        earnings_catalog: Arc<LiveEarningsCatalog>,
    ) -> Self {
        Self {
            app,
            services,
            earnings_catalog,
            lock: Mutex::new(()),
        }
    }

    fn reload_and_sync(&self) -> Vec<serde_json::Value> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let own = self.services.own_services();
        self.sync_locked();
        own
    }

    pub(crate) fn sync(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.sync_locked();
    }

    fn sync_locked(&self) {
        let loaded = self.services.catalog_provider().own();
        let active = self.app.with_store(|s| {
            let mut stmt = s
                .connection()
                .prepare("SELECT slug FROM custom_services WHERE deleted = 0")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<rusqlite::Result<BTreeSet<String>>>()
        });
        let custom = match active {
            Ok(Ok(slugs)) => loaded
                .into_iter()
                .filter(|svc| slugs.contains(&svc.slug))
                .map(|svc| custom_service_meta(&svc.slug, &svc.name))
                .collect(),
            _ => loaded
                .into_iter()
                .map(|svc| custom_service_meta(&svc.slug, &svc.name))
                .collect(),
        };
        self.earnings_catalog.set_custom(custom);
    }
}

/// The parts that a test gives itself.
pub struct Parts {
    pub engine: DockerEngine,
    pub catalog: Arc<DesktopCatalogProvider>,
    /// Those that this crate does not fill: the keychain and what is not connected yet.
    pub others: Engines,
    pub lookup: EgressLookup,
    pub providers: Providers,
    pub fleet: FleetParts,
    pub ip_checks: IpChecks,
    pub native: NativeParts,
    pub activity: ActivityParts,
    /// How often the usage of the containers is read.
    pub usage_every: Duration,
    /// How long a round of the hold, the recovery and a new engine takes. Only a test has
    /// another one than [`FENCE_GUARD`].
    pub round: Duration,
    /// Called at the begin of each round of the loops, with the name of the loop. Only a test
    /// does something there.
    pub each_round: fn(&Arc<DesktopApp>, &'static str),
}

impl Parts {
    /// The parts of the product.
    pub fn product() -> Self {
        Self {
            engine: DockerEngine::from_env(),
            catalog: Arc::new(DesktopCatalogProvider::new(shipped().catalog())),
            others: Engines {
                // Only for the rule that an earlier version left ([`Fleet::look_for_an_old_rule`]).
                firewall: Arc::new(OsFirewall),
                ..Engines::product()
            },
            lookup: public_ip_now,
            providers: Providers::product(),
            fleet: FleetParts::product(),
            ip_checks: IpChecks::product(),
            native: NativeParts::product(),
            activity: ActivityParts::product(),
            usage_every: USAGE_SAMPLE_INTERVAL,
            round: FENCE_GUARD,
            each_round: |_, _| {},
        }
    }
}

/// The app with its real parts.
#[derive(Clone)]
pub struct Desktop {
    pub app: Arc<DesktopApp>,
    pub services: Arc<ServiceManager>,
    pub earnings: Arc<EarningsApp>,
    /// The catalog that `earnings` was made with.
    pub earnings_catalog: Arc<LiveEarningsCatalog>,
    pub fleet: Arc<Fleet>,
    pub deploys: Arc<Deploys>,
    pub native: Arc<Native>,
    own_sync: Arc<OwnSync>,
    parts: Arc<Loops>,
}

struct Loops {
    docker: LiveDocker,
    fence: Arc<Reconciler<LiveDocker>>,
    set_aside: SetAsides,
    jobs: Arc<LiveJobs>,
    dashboard: Dashboard,
    ip_checks: IpChecks,
    activity: ActivityParts,
    /// Open from the start of the app on.
    activity_now: OnceLock<Arc<ActivityService>>,
    usage_every: Duration,
    round: Duration,
    each_round: fn(&Arc<DesktopApp>, &'static str),
}

impl Desktop {
    /// Put the parts together. Docker is not asked anything before [`Self::start`], except by a
    /// question for its status, which changes nothing.
    pub fn new(parts: Parts, events: Arc<dyn EventSink>) -> Self {
        let Parts {
            engine,
            catalog,
            others,
            lookup,
            providers,
            fleet,
            ip_checks,
            native,
            activity,
            usage_every,
            round,
            each_round,
        } = parts;
        let devices = Arc::clone(providers.balances.devices());
        let link = EarningsLink::default();
        // From the first moment, so that no command can be faster than the start.
        engine.need_first_pass();
        let settling = engine.open_deploys();
        type Made = (
            LiveDocker,
            Arc<Reconciler<LiveDocker>>,
            Arc<FenceLock>,
            Arc<Fleet>,
        );
        let made: OnceLock<Made> = OnceLock::new();
        let app = DesktopApp::with_engines(events, |app, slugs| {
            let docker = LiveDocker {
                app: app.clone(),
                engine: engine.clone(),
                catalog: Arc::clone(&catalog),
            };
            let lock = Arc::new(FenceLock::new(slugs.clone()));
            let mut gated = GatedStarts::new(docker.clone(), slugs.clone(), gated_in(&docker));
            gated.settling = Arc::clone(&settling);
            let (keys, wall) = (Arc::clone(&others.keychain), Arc::clone(&others.firewall));
            let fleet = Fleet::new(app, keys, wall, Arc::clone(&catalog), devices, fleet);
            let fleet = Arc::new(fleet);
            let io = LiveFence::new(docker.clone(), lookup, Arc::clone(&fleet));
            let io = Arc::new(io);
            let fence = Arc::new(Reconciler::new(gated, io, Arc::clone(&lock)));
            let (docker, fence, _, fleet) = made.get_or_init(|| (docker, fence, lock, fleet));
            Engines {
                runtime: Arc::new(docker.engine.clone()),
                lan_fence: Arc::clone(fence) as _,
                catalog: Arc::clone(&catalog) as Arc<dyn CatalogProvider>,
                scheduler: Arc::new(link.clone()),
                pairing: Arc::clone(fleet) as _,
                upstream: Arc::clone(fleet) as _,
                firewall: fleet.firewall(),
                ..others
            }
        });
        let (docker, fence, lock, fleet) = made.into_inner().expect("the engines were made");
        docker.engine.ends_with(app.cancellation_token());
        app.set_native_services(Native::names_in(&catalog, &native));
        let native = Native::new(
            Arc::clone(&app),
            docker.clone(),
            Arc::clone(&catalog),
            native,
        );
        let native = Arc::new(native);
        fleet.programs_of(&native);
        let slugs = app.slug_locker().clone();
        let (earnings, earnings_catalog) = earnings::put_together(
            &app,
            catalog.shared_catalog(),
            &link,
            providers,
            &fleet,
            &docker.engine,
        );
        let services = ServiceManager::with_catalog_provider(Arc::clone(&app), catalog);
        let set_aside = SetAsides::new(
            Arc::new(FenceLocks::new(slugs.clone(), lock)),
            Arc::clone(&settling),
            gated_in(&docker),
        );
        let dashboard = Dashboard::new(&app, &docker);
        let jobs = Arc::new(LiveJobs {
            docker: docker.clone(),
            settling,
            retrier: FailedStartRetrier::new(slugs),
        });
        let services = Arc::new(services);
        let own_sync = Arc::new(OwnSync::new(
            Arc::clone(&app),
            Arc::clone(&services),
            Arc::clone(&earnings_catalog),
        ));
        let deploys = Deploys::new(
            Arc::clone(&app),
            Arc::clone(&services),
            Arc::clone(&earnings),
            Arc::clone(&own_sync),
            Arc::clone(&fleet),
            Arc::clone(&native),
        );
        Self {
            app,
            services,
            earnings,
            earnings_catalog,
            fleet,
            deploys: Arc::new(deploys),
            native,
            own_sync,
            parts: Arc::new(Loops {
                docker,
                fence,
                set_aside,
                jobs,
                dashboard,
                ip_checks,
                activity,
                activity_now: OnceLock::new(),
                usage_every,
                round,
                each_round,
            }),
        }
    }

    /// Start the app. When this returns, its settings and its store are open. What changes Docker
    /// goes on in tasks on `on`, and [`DesktopApp::shutdown`] waits for their steps.
    ///
    /// Two apps on one folder would both read the balances and change Docker. So this needs the
    /// turn of the folder, and the caller keeps it until the app has stopped.
    pub fn start(&self, opts: StartupOptions, on: &Handle, _turn: &WorkTurn) -> Result<(), String> {
        // Before the app is ready: from then on a save can have the fence checked, and that would
        // start what the user stopped. Only the places are said here, nothing is written.
        let data = opts.app_dir.join("data");
        let engine = &self.parts.docker.engine;
        engine.set_settling_dir(data.join(SETTLING_DIR));
        engine.set_holds_dir(&data.join(HOLDS_DIR));
        let stopped = &self.parts.fence.gated.stopped;
        stopped.set_file(data.join(STOPPED_FILE));
        self.fleet.open(&opts.app_dir, &opts.hostname);
        self.native.open(&opts.app_dir);

        let app_dir = opts.app_dir.clone();
        self.app.startup(opts)?;
        self.open_activity(&app_dir);
        // The services of the user are in the store, which is open only now.
        self.own_services();

        let (first, done) = watch::channel(false);
        // It outlives a round that fails, so that the two loops below still wait for it.
        let first = Arc::new(first);
        self.keep(on, move |app, _| app.keep_in_order(Arc::clone(&first)));
        self.keep(on, Self::keep_the_hold);
        let after = done.clone();
        self.keep(on, move |app, again| {
            app.settle_deploys(after.clone(), again)
        });
        let after = done.clone();
        self.keep(on, move |app, _| app.keep_the_fence(after.clone()));
        self.keep(on, move |app, _| app.keep_the_images(done.clone()));
        self.keep(on, Self::keep_the_activity);
        self.keep(on, |app, _| app.keep_the_ip_checks());
        self.keep(on, |app, _| app.keep_the_programs());
        self.keep(on, |app, _| app.keep_the_usage());
        self.keep(on, |this, _| {
            earnings::keep_the_rates(this.app, this.earnings)
        });
        if let Some(port) = self.fleet.listen(&self.earnings) {
            let port = Arc::new(port);
            self.keep(on, move |this, _| this.fleet.serve(Arc::clone(&port)));
        }
        // It reads the balances that are due, and then all of them in the interval of the settings.
        let _in = on.enter();
        self.earnings.resume_scheduler();
        self.keep(on, |this, _| this.fleet.keep_the_links());
        self.keep(on, |this, _| this.fleet.keep_the_miners());
        self.keep(on, |this, _| this.fleet.keep_the_link());
        Ok(())
    }

    /// Reload the user's custom services for the window and sync `earnings_catalog` under one lock.
    pub fn own_services(&self) -> Vec<serde_json::Value> {
        self.own_sync.reload_and_sync()
    }

    /// What a start does only where the user is. The window calls it after [`Self::start`]. The
    /// helper leaves it for the next window.
    pub async fn start_for_the_user(&self, app_dir: &Path) {
        if let Err(e) = unread::show(&self.app, app_dir) {
            eprintln!("cannot show what the background helper kept: {e}");
        }
        self.app.deliver_startup_effects().await;
        self.fleet.look_for_an_old_rule().await;
    }

    /// Run a loop until the app closes. A fault in it (a panic) would end it without a word, and
    /// what it watches over would run on. So the user is told, once, and it begins again after
    /// the time of one round. `run` gets whether this is such a new begin.
    fn keep<F>(&self, on: &Handle, run: impl Fn(Self, bool) -> F + Send + 'static)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let this = self.clone();
        on.spawn(async move {
            let cancel = this.app.cancellation_token();
            let mut again = false;
            while let Err(e) = tokio::spawn(run(this.clone(), again)).await {
                if !e.is_panic() || cancel.is_cancelled() {
                    return;
                }
                let app = Arc::clone(&this.app);
                // In a task too: a fault here must not end this one.
                let tell = async move { app.tell(&say("go.runtime.guard.loopFailed", &[])) };
                let _ = tokio::spawn(tell).await;
                let pause = tokio::time::sleep(this.parts.round);
                if cancel.run_until_cancelled(pause).await.is_none() {
                    return;
                }
                again = true;
            }
        });
    }

    /// On an engine that is new here, what may not run from this computer's own IP is held, then
    /// the deploys that did not finish are settled, and only then anything else starts there.
    /// `first` says that the first round is over.
    async fn keep_in_order(self, first: Arc<watch::Sender<bool>>) {
        let cancel = self.app.cancellation_token();
        let mut tick = self.rounds(false);
        loop {
            let Ok(work) = self.app.running().begin() else {
                return;
            };
            (self.parts.each_round)(&self.app, "order");
            let settled = self.put_in_order().await;
            if first.send_replace(true) {
                // The filter of the fence is not on this engine yet.
                if settled {
                    self.app.due().fence.notify_one();
                }
            }
            if settled && !cancel.is_cancelled() {
                // What it cannot list now, a later look has.
                let _ = self.services.refresh_deployments().await;
                self.app.emit_changed();
            }
            drop(work);
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
        }
    }

    /// Each round, and at once after a save that asks for it, what may not run from this
    /// computer's own IP is held. A recovery can take a minute, and this does not wait for it.
    async fn keep_the_hold(self, again: bool) {
        let cancel = self.app.cancellation_token();
        let mut tick = self.rounds(again);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                () = self.app.due().hold.notified() => {}
                _ = tick.tick() => {}
            }
            let Ok(_work) = self.app.running().begin() else {
                return;
            };
            (self.parts.each_round)(&self.app, "hold");
            self.services.hold_direct().await;
            self.native.hold_direct().await;
        }
    }

    /// Whether the engine was new, and is in order now. Until then nothing starts there, and the
    /// next round tries again.
    ///
    /// Where something may not run directly, nobody knows without a list of the containers whether
    /// it does, so the engine is not in order. One container that cannot be stopped, or one deploy that cannot be settled, does
    /// not keep the other services down for ever: the user reads about it, the rounds of the hold
    /// and of the deploys try again, and a start of that service is refused by its own checks.
    async fn put_in_order(&self) -> bool {
        let engine = &self.parts.docker.engine;
        let cancel = self.app.cancellation_token();
        let new = match engine.engine_now(&cancel).await {
            Ok((_, false)) => return false,
            Ok((new, true)) => new,
            Err(_) if cancel.is_cancelled() => return false,
            Err(_) => {
                // The user reads that Docker does not answer.
                self.services.hold_direct().await;
                return false;
            }
        };
        // Another one can come meanwhile. That one is not touched: it gets a hold of its own first.
        let on = engine.only_on(&new);
        // First: with only proxies allowed, each second of a direct container is traffic from this
        // computer's own IP.
        if !self.services.hold_direct_on(on.engine()).await.listed {
            return false;
        }
        let hidden = self.hide_unfinished(on.engine()).await;
        for text in self.set_aside_on(&on).recover_all(&cancel).await {
            self.tell(&text);
        }
        drop(hidden);
        let still = matches!(engine.engine_now(&cancel).await, Ok((now, _)) if now == new);
        if still && !cancel.is_cancelled() {
            engine.first_pass_done(&new);
        }
        still
    }

    /// Show what became of a deploy. Docker's own words are in it, so no login stays in it.
    fn tell(&self, text: &str) {
        self.app.tell(&self.services.without_any_secret(text));
    }

    /// Until the answer is dropped, no text has what the containers of the unfinished deploys were
    /// started with. It is read before a step can remove one. When Docker does not say it, the
    /// saved logins are still taken out.
    async fn hide_unfinished(&self, engine: &DockerEngine) -> Option<HiddenTexts> {
        let cancel = self.app.cancellation_token();
        let started = engine.environments_of_unfinished(&cancel).await.ok()?;
        Some(self.services.hide_environments(&started))
    }

    /// The deploys that are not finished, on `one` only.
    fn set_aside_on(&self, one: &OneEngine) -> SetAside<LiveDocker> {
        let engine = one.engine().clone();
        let docker = LiveDocker {
            engine: engine.clone(),
            ..self.parts.docker.clone()
        };
        let set_aside = &self.parts.set_aside;
        set_aside.on(one.name(), docker, Arc::new(engine))
    }

    /// Settle what a deploy left behind, also one of the other process. This is a task of its own:
    /// one round can take a minute, and the hold must not wait for it.
    async fn settle_deploys(self, first: watch::Receiver<bool>, again: bool) {
        let cancel = self.app.cancellation_token();
        if !wait_for(first, &cancel).await {
            return;
        }
        let mut tick = self.rounds(again);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let Ok(_work) = self.app.running().begin() else {
                return;
            };
            (self.parts.each_round)(&self.app, "deploys");
            let engine = &self.parts.docker.engine;
            let mut hidden = None;
            let said = match engine.engine_now(&cancel).await {
                // The hold comes first there.
                Ok((_, true)) => continue,
                Ok((on, false)) => {
                    let on = engine.only_on(&on);
                    if engine.open_deploys().all() != AllDeploys::default() {
                        hidden = self.hide_unfinished(on.engine()).await;
                    }
                    self.set_aside_on(&on).guard_pass(&cancel).await
                }
                Err(_) if cancel.is_cancelled() => return,
                // One that answers in a moment can be a new one, so nothing is changed.
                Err(e) => self.parts.set_aside.without_engine(&e.to_string()),
            };
            for text in &said {
                self.tell(text);
            }
            drop(hidden);
        }
    }

    /// The first one comes after the time of one round, or `at_once`.
    fn rounds(&self, at_once: bool) -> Interval {
        let round = self.parts.round;
        let wait = if at_once { Duration::ZERO } else { round };
        let mut tick = interval_at(Instant::now() + wait, round);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tick
    }

    async fn keep_the_fence(self, first: watch::Receiver<bool>) {
        let cancel = self.app.cancellation_token();
        if !wait_for(first, &cancel).await {
            return;
        }
        let jobs = Arc::clone(&self.parts.jobs);
        let fence = self.parts.fence.as_ref();
        run_fence(fence, jobs, &self.app.due().fence, cancel).await;
    }
}

/// Wait until `first` is true. `false`: the app closes.
async fn wait_for(
    mut first: watch::Receiver<bool>,
    cancel: &tokio_util::sync::CancellationToken,
) -> bool {
    let done = cancel
        .run_until_cancelled(first.wait_for(|done| *done))
        .await;
    matches!(done, Some(Ok(_)))
}

fn gated_in(docker: &LiveDocker) -> impl Fn(&str) -> bool + Send + Sync + 'static {
    let docker = docker.clone();
    move |slug| docker.is_gated(slug)
}
