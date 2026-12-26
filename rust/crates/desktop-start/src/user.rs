//! What the user does with the containers of this computer. The commands of the window call this,
//! and nothing else: after each one the next pass over the deploys that did not finish does not
//! wait, the screens read again, and an error goes to the bell too.

use crate::Desktop;
use cashpilot_desktop_app::{DeploymentRecord, RemovalPlan, RemovalResult};
use cashpilot_desktop_services::lifecycle::{IsolationResult, RemovalRequest};

impl Desktop {
    pub async fn start_service(&self, slug: &str) -> Result<(), String> {
        let done = self.services.start_service(slug).await;
        self.by_user("start", slug, done)
    }

    pub async fn stop_service(&self, slug: &str) -> Result<(), String> {
        self.parts.dashboard.stopped_by_user(slug, 1);
        let done = self.services.stop_service(slug).await;
        self.by_user("stop", slug, done)
    }

    pub async fn restart_service(&self, slug: &str) -> Result<(), String> {
        self.parts.dashboard.stopped_by_user(slug, 1);
        let done = self.services.restart_service(slug).await;
        self.by_user("restart", slug, done)
    }

    /// Copy `n`, 2 and up. The first one is the service.
    pub async fn start_service_copy(&self, slug: &str, n: u32) -> Result<(), String> {
        let done = self.services.start_service_copy(slug, n).await;
        self.by_user("start", slug, done)
    }

    pub async fn stop_service_copy(&self, slug: &str, n: u32) -> Result<(), String> {
        self.parts.dashboard.stopped_by_user(slug, n);
        let done = self.services.stop_service_copy(slug, n).await;
        self.by_user("stop", slug, done)
    }

    pub async fn plan_service_removal(&self, slug: &str) -> Result<RemovalPlan, String> {
        self.services.plan_service_removal(slug).await
    }

    pub async fn remove_service_report(
        &self,
        slug: &str,
        request: &RemovalRequest,
    ) -> Result<RemovalResult, String> {
        let done = self.services.remove_service_report(slug, request).await;
        self.by_user("remove", slug, done)
    }

    /// Put the filter of the LAN fence in place, then deploy each running service again behind it.
    pub async fn enable_isolation(&self) -> Result<IsolationResult, String> {
        // It says its own errors, one for the filter and one for each service in the answer.
        let done = self.services.enable_isolation().await;
        if let Ok(done) = &done {
            for slug in done.moved.iter().chain(done.failed.keys()) {
                self.parts.set_aside.acted(slug);
            }
        }
        self.app.emit_changed();
        done
    }

    /// The rows of the services, after a look at what Docker has now.
    pub async fn refresh_deployments(&self) -> Result<Vec<DeploymentRecord>, String> {
        self.services.refresh_deployments().await
    }

    /// The user did something with `slug`. A step that failed for it can go now, and what did not
    /// work can still have changed something, so the screens read again either way.
    fn by_user<T>(&self, what: &str, slug: &str, done: Result<T, String>) -> Result<T, String> {
        self.parts.set_aside.acted(slug);
        // Docker can repeat what it got.
        let done = done.map_err(|e| self.services.without_secrets(slug, &e));
        if let Err(e) = &done {
            self.app.emit_error(what, e);
        }
        self.app.emit_changed();
        done
    }
}
