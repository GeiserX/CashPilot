//! The start of the Desktop app with its real parts. The window calls it, and the background
//! helper will: neither connects a part or a loop itself.
//!
//! Everything that changes a service has the one locker of the app, everything that changes the
//! LAN fence its one lock, and everything reads the same notes about deploys that did not finish.
#![forbid(unsafe_code)]

mod docker;
mod fence;
mod jobs;

use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{CatalogProvider, DesktopApp, Engines, EventSink, StartupOptions};
use cashpilot_desktop_fence::failed_starts::FailedStartRetrier;
use cashpilot_desktop_fence::gated::{FENCE_GUARD, GatedStarts};
use cashpilot_desktop_fence::reconcile::{Reconciler, run_fence};
use cashpilot_desktop_fence::setaside::{FenceLock, FenceLocks, SetAside};
use cashpilot_desktop_services::catalog_view::shipped;
use cashpilot_desktop_services::{DesktopCatalogProvider, ServiceManager};
use cashpilot_docker_engine::DockerEngine;
use docker::LiveDocker;
pub use fence::EgressLookup;
use fence::{LiveFence, public_ip_now};
use jobs::LiveJobs;
use std::sync::{Arc, OnceLock};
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

/// The parts that a test gives itself.
pub struct Parts {
    pub engine: DockerEngine,
    pub catalog: Arc<DesktopCatalogProvider>,
    /// Those that this crate does not fill: the keychain and what is not connected yet.
    pub others: Engines,
    pub lookup: EgressLookup,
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
            others: Engines::product(),
            lookup: public_ip_now,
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
    parts: Arc<Loops>,
}

struct Loops {
    docker: LiveDocker,
    fence: Arc<Reconciler<LiveDocker>>,
    set_aside: SetAside<LiveDocker>,
    jobs: Arc<LiveJobs>,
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
            round,
            each_round,
        } = parts;
        // From the first moment, so that no command can be faster than the start.
        engine.need_first_pass();
        let settling = engine.open_deploys();
        let made: OnceLock<(LiveDocker, Arc<Reconciler<LiveDocker>>, Arc<FenceLock>)> =
            OnceLock::new();
        let app = DesktopApp::with_engines(events, |app, slugs| {
            let docker = LiveDocker {
                app: app.clone(),
                engine: engine.clone(),
                catalog: Arc::clone(&catalog),
            };
            let lock = Arc::new(FenceLock::new(slugs.clone()));
            let mut gated = GatedStarts::new(docker.clone(), slugs.clone(), gated_in(&docker));
            gated.settling = Arc::clone(&settling);
            let io = Arc::new(LiveFence::new(docker.clone(), lookup));
            let fence = Arc::new(Reconciler::new(gated, io, Arc::clone(&lock)));
            let (docker, fence, _) = made.get_or_init(|| (docker, fence, lock));
            Engines {
                runtime: Arc::new(docker.engine.clone()),
                lan_fence: Arc::clone(fence) as _,
                catalog: Arc::clone(&catalog) as Arc<dyn CatalogProvider>,
                ..others
            }
        });
        let (docker, fence, lock) = made.into_inner().expect("the engines were made");
        let slugs = app.slug_locker().clone();
        let services = ServiceManager::with_catalog_provider(Arc::clone(&app), catalog);
        let set_aside = SetAside::new(
            docker.clone(),
            Arc::clone(&app.engines().runtime),
            Arc::new(FenceLocks::new(slugs.clone(), lock)),
            Arc::clone(&settling),
            gated_in(&docker),
        );
        let jobs = Arc::new(LiveJobs {
            docker: docker.clone(),
            settling,
            retrier: FailedStartRetrier::new(slugs),
        });
        Self {
            app,
            services: Arc::new(services),
            parts: Arc::new(Loops {
                docker,
                fence,
                set_aside,
                jobs,
                round,
                each_round,
            }),
        }
    }

    /// Start the app. When this returns, its settings and its store are open. What changes Docker
    /// goes on in tasks on `on`, and [`DesktopApp::shutdown`] waits for their steps.
    pub fn start(&self, opts: StartupOptions, on: &Handle) -> Result<(), String> {
        // Before the app is ready: from then on a save can have the fence checked, and that would
        // start what the user stopped. Only the places are said here, nothing is written.
        let data = opts.app_dir.join("data");
        let engine = &self.parts.docker.engine;
        engine.set_settling_dir(data.join(SETTLING_DIR));
        engine.set_holds_dir(&data.join(HOLDS_DIR));
        let stopped = &self.parts.fence.gated.stopped;
        stopped.set_file(data.join(STOPPED_FILE));

        self.app.startup(opts)?;
        // The services of the user are in the store, which is open only now.
        let own = self.services.reload_custom_overlay();
        if let Err(e) = own.and_then(|()| self.app.read_catalog_again()) {
            self.app.emit_error("catalog", &e);
        }

        let (first, done) = watch::channel(false);
        // It outlives a round that fails, so that the two loops below still wait for it.
        let first = Arc::new(first);
        self.keep(on, move |app, _| app.keep_in_order(Arc::clone(&first)));
        self.keep(on, Self::keep_the_hold);
        let after = done.clone();
        self.keep(on, move |app, again| {
            app.settle_deploys(after.clone(), again)
        });
        self.keep(on, move |app, _| app.keep_the_fence(done.clone()));
        Ok(())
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
        }
    }

    /// Whether the engine was new, and is in order now.
    async fn put_in_order(&self) -> bool {
        let engine = &self.parts.docker.engine;
        let now = engine.engine_now().await;
        if matches!(now, Ok((_, false))) {
            return false;
        }
        // First: with only proxies allowed, each second of a direct container is traffic from this
        // computer's own IP. One that does not answer is told.
        self.services.hold_direct().await;
        let Ok((new, _)) = now else {
            return false;
        };
        let cancel = self.app.cancellation_token();
        for text in self.parts.set_aside.recover_all(&cancel).await {
            self.app.tell(&text);
        }
        // Another one can have come meanwhile, and that was not put in order.
        let still = matches!(engine.engine_now().await, Ok((now, _)) if now == new);
        if still && !cancel.is_cancelled() {
            engine.first_pass_done(&new);
        }
        still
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
            // On a new engine the hold comes first. One that does not answer is told.
            if let Ok((_, true)) = self.parts.docker.engine.engine_now().await {
                continue;
            }
            let said = self.parts.set_aside.guard_pass(&cancel).await;
            for text in &said {
                self.app.tell(text);
            }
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
