//! Activity: every 5 minutes, what each service does on the network (Go `activity_sampler.go`).
//! It is off until the user switches it on. The process that works on the data folder does the
//! rounds, so never the window and the helper both.

use crate::Desktop;
pub use cashpilot_desktop_activity::{ActivityDetail, ActivityService, ActivityView};
use cashpilot_desktop_activity::{DockerActivityEngine, IPGEO_URL, until_next_round};
use cashpilot_desktop_app::ERR_STILL_STARTING;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;

/// What the rounds work with.
#[derive(Clone)]
pub struct ActivityParts {
    /// Where the table of the networks and countries comes from. Empty: it is never downloaded,
    /// which only a test wants.
    pub networks: String,
    /// How long it is to the next round, at this second.
    pub next: fn(i64) -> Duration,
}

impl ActivityParts {
    pub fn product() -> Self {
        Self {
            networks: IPGEO_URL.to_owned(),
            next: until_next_round,
        }
    }
}

impl Desktop {
    /// The Activity of this data folder. An error: the app is not ready, and it says why.
    pub fn activity(&self) -> Result<&Arc<ActivityService>, String> {
        self.app.ready()?;
        let open = self.parts.activity_now.get();
        open.ok_or_else(|| ERR_STILL_STARTING.to_owned())
    }

    /// With the settings that the start read.
    pub(crate) fn open_activity(&self, app_dir: &Path) {
        self.parts.activity_now.get_or_init(|| {
            let docker = Arc::new(self.parts.docker.engine.clone());
            let engine = Arc::new(DockerActivityEngine::new(docker));
            let networks = self.parts.activity.networks.clone();
            let app = Arc::clone(&self.app);
            Arc::new(ActivityService::with_geo_url(
                app, app_dir, engine, networks,
            ))
        });
    }

    /// One round after each 5 minutes of the clock. The deletion of what is old is done at the start
    /// and then once an hour, also while Activity is off or Docker is not there.
    ///
    /// A round is one step of the app: closing cancels it and waits until its helper containers are
    /// gone, but only as long as for every step. What a Docker that hangs keeps, the next start
    /// removes.
    pub(crate) async fn keep_the_activity(self, _again: bool) {
        let Ok(activity) = self.activity().cloned() else {
            return;
        };
        let cancel = self.app.cancellation_token();
        let runner = Arc::new(activity.runner());
        let mut first = true;
        loop {
            let wait = match first {
                true => Duration::ZERO,
                false => (self.parts.activity.next)(chrono::Utc::now().timestamp()),
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
            let Ok(work) = self.app.running().begin() else {
                return;
            };
            // It waits for the disk and for other writers, so not on this async worker.
            let (activity, runner) = (Arc::clone(&activity), Arc::clone(&runner));
            let (app, cancel) = (Arc::clone(&self.app), cancel.clone());
            let (each_round, on) = (self.parts.each_round, Handle::current());
            let round = tokio::task::spawn_blocking(move || {
                let _work = work;
                let now = chrono::Utc::now().timestamp();
                if first {
                    return on.block_on(activity.begin(&runner, cancel, now));
                }
                each_round(&app, "activity");
                on.block_on(activity.activity_tick(&runner, cancel, now));
            });
            match round.await {
                Ok(()) => first = false,
                Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
                // The runtime ends.
                Err(_) => return,
            }
        }
    }
}
