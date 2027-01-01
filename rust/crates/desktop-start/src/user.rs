//! What the user does with the containers of this computer. The commands of the window call this,
//! and nothing else: after each one the next pass over the deploys that did not finish does not
//! wait, the screens read again, and an error goes to the bell too.

use crate::Desktop;
use crate::native::Place;
use cashpilot_desktop_app::{DeploymentRecord, RemovalPlan, RemovalResult};
use cashpilot_desktop_native::native::NATIVE_RUNTIME_KIND;
use cashpilot_desktop_services::lifecycle::{self, IsolationResult, RemovalRequest};

impl Desktop {
    pub async fn start_service(&self, slug: &str) -> Result<(), String> {
        let done = match self.native.held_here(slug).await {
            Ok(Some(alone)) => self.native.start(alone, slug).await,
            Ok(None) => self.services.start_service(slug).await,
            Err(e) => Err(e),
        };
        self.by_user("start", slug, done)
    }

    pub async fn stop_service(&self, slug: &str) -> Result<(), String> {
        self.parts.dashboard.stopped_by_user(slug, 1);
        let done = match self.native.place_to_end(slug).await {
            Ok(Place::Here(alone)) => self.native.stop(alone, slug).await,
            // Its first deploy has ended, and that was all.
            Ok(Place::Nowhere(_alone)) => {
                lifecycle::record_runtime_event(&self.app, slug, "stopped", "");
                Ok(())
            }
            Ok(Place::Docker) => self.services.stop_service(slug).await,
            Err(e) => Err(e),
        };
        self.by_user("stop", slug, done)
    }

    pub async fn restart_service(&self, slug: &str) -> Result<(), String> {
        self.parts.dashboard.stopped_by_user(slug, 1);
        let done = match self.native.held_here(slug).await {
            Ok(Some(alone)) => self.native.restart(alone, slug).await,
            Ok(None) => self.services.restart_service(slug).await,
            Err(e) => Err(e),
        };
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
        if self.native.is_removed_here(slug).await? {
            return Ok(self.native.plan_removal(slug));
        }
        self.services.plan_service_removal(slug).await
    }

    pub async fn remove_service_report(
        &self,
        slug: &str,
        request: &RemovalRequest,
    ) -> Result<RemovalResult, String> {
        let done = match self.native.place_to_end(slug).await {
            Ok(Place::Here(alone) | Place::Nowhere(alone)) => {
                self.remove_program(alone, slug, request).await
            }
            Ok(Place::Docker) => self.services.remove_service_report(slug, request).await,
            Err(e) => Err(e),
        };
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

    /// The rows of the services, after a look at what runs now.
    pub async fn refresh_deployments(&self) -> Result<Vec<DeploymentRecord>, String> {
        let programs = self.native.refresh();
        // Docker says what its containers do, also while the programs cannot be read. Those keep
        // their rows, and the user reads why this list is not complete.
        let seen = self.services.refresh_deployments().await;
        programs?;
        let Err(e) = seen else {
            return seen;
        };
        // A reachable engine can still refuse the list. Keep that error.
        let status = self.app.runtime_status().await;
        if status.available {
            return Err(e);
        }
        // A fresh install and a computer running only native programs need no Docker.
        let mut rows = lifecycle::list_deployments(&self.app)?;
        if rows.iter().all(|row| row.runtime == NATIVE_RUNTIME_KIND) {
            self.app.fill_usage(&mut rows);
            return Ok(rows);
        }
        // Keep the error for a deployment that needs Docker. The runtime can explain
        // a missing socket in the user's language.
        if status.message.is_empty() {
            Err(e)
        } else {
            Err(status.message)
        }
    }

    /// The last lines of the log of a service, without its logins.
    pub async fn get_logs(&self, slug: &str, lines: usize) -> Result<String, String> {
        if !self.native.runs_here(slug)? {
            return self.services.get_logs(slug, lines).await;
        }
        let read = async { self.native.logs(slug, lines) };
        self.services.clean_log(slug, read).await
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
