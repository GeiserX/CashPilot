//! What the guard of the LAN fence does beside the fence: a container that Docker could not start
//! when it started itself gets another try.

use crate::docker::LiveDocker;
use cashpilot_desktop_app::{BoxFuture, HeldSlug, OpenDeploys, RouteError, Settled};
use cashpilot_desktop_fence::docker::{DirectStart, Docker, DockerError, settled};
use cashpilot_desktop_fence::failed_starts::{
    FailedStart, FailedStartRetrier, RetryHost, failed_starts,
};
use cashpilot_desktop_fence::reconcile::GuardJobs;
use cashpilot_desktop_services::lifecycle::{
    get_deployment, record_runtime_event, update_deployment_status,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// The runtime of a service that runs without Docker (Go `NativeRuntimeKind`).
const NATIVE: &str = "native";

pub(crate) struct LiveJobs {
    pub docker: LiveDocker,
    pub settling: Arc<OpenDeploys>,
    pub retrier: FailedStartRetrier,
}

impl DirectStart for LiveJobs {
    fn direct_start_allowed(&self, slug: &str, leaving: Option<i64>) -> Result<(), RouteError> {
        self.docker.direct_start_allowed(slug, leaving)
    }
}

impl RetryHost for LiveJobs {
    fn failed_starts(&self) -> BoxFuture<'_, Option<Result<Vec<FailedStart>, String>>> {
        Box::pin(async { Some(failed_starts(&self.docker).await.map_err(|e| e.to_string())) })
    }

    fn on_docker(&self, slug: &str) -> bool {
        let row = self.docker.app().and_then(|app| get_deployment(&app, slug));
        row.is_ok_and(|row| row.is_none_or(|d| d.runtime != NATIVE))
    }

    fn settled<'a>(
        &'a self,
        held: &'a HeldSlug,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Settled<'a>, String>> {
        Box::pin(settled(&self.docker, &self.settling, held, id))
    }

    fn start<'a>(
        &'a self,
        settled: Settled<'a>,
        failed: &'a FailedStart,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let started = async {
                let text = |e: DockerError| e.to_string();
                let labels = self
                    .docker
                    .inspect(settled.id())
                    .await
                    .map_err(text)?
                    .labels;
                let (slug, labels) = (&failed.slug, labels.unwrap_or_default());
                let net = self.docker.network_for_start(slug, &failed.name, &labels);
                let net = net.await?;
                let started = self.docker.start(settled, net.as_ref());
                started.await.map_err(text)
            }
            .await;
            match &started {
                Ok(()) => {
                    if failed.instance <= 1
                        && let Ok(app) = self.docker.app()
                    {
                        // The next look at Docker says the same.
                        let _ = update_deployment_status(&app, &failed.slug, "running");
                    }
                    self.record_event(&failed.slug, "started", "");
                }
                Err(why) => self.record_event(&failed.slug, "start_error", why),
            }
            started
        })
    }

    fn record_event(&self, slug: &str, event: &str, detail: &str) {
        if let Ok(app) = self.docker.app() {
            record_runtime_event(&app, slug, event, detail);
        }
    }
}

impl GuardJobs for LiveJobs {
    fn start_failed_starts(&self, cancel: CancellationToken) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let Ok(app) = self.docker.app() else {
                return;
            };
            // What began is recorded before the store closes.
            let Ok(_work) = app.running().begin() else {
                return;
            };
            if !self
                .retrier
                .start_failed_starts(self, &cancel)
                .await
                .is_empty()
            {
                app.emit_changed();
            }
        })
    }

    fn not_checked(&self, why: &str) {
        if let Some(app) = self.docker.app.upgrade() {
            app.emit_notice("isolation", why);
        }
    }
}
