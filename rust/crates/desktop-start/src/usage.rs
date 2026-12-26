//! The usage of the services: a reading of every container and program is kept, and a copy that has almost no
//! traffic any more gets an alert (Go `usage_sampler.go` and `stall_alerts.go`).

use crate::Desktop;
use cashpilot_desktop_app::AppState;
use cashpilot_desktop_earnings::stall::stall_hook;
use cashpilot_desktop_usage::sampler::now_unix_f64;
use cashpilot_desktop_usage::{docker_proxied_units_reader, keep_usage, read_containers};
use std::sync::Arc;
use tokio::time::{MissedTickBehavior, interval};

impl Desktop {
    /// Read at once, then every [`crate::Parts::usage_every`]. Only the process that has the turn
    /// of the folder does this, so no traffic is counted twice.
    pub(crate) async fn keep_the_usage(self) {
        let cancel = self.app.cancellation_token();
        let engine = Arc::new(self.parts.docker.engine.clone());
        let proxied = docker_proxied_units_reader(engine);
        // The server that watches this computer gives the alerts itself.
        let fleet = Arc::clone(&self.fleet);
        let judged = move |now| !fleet.stall_server(now).is_empty();
        let stalls = stall_hook(Arc::clone(&self.earnings), judged);
        let mut tick = interval(self.parts.usage_every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let Ok(_work) = self.app.running().begin() else {
                return;
            };
            (self.parts.each_round)(&self.app, "usage");
            let docker = read_containers(&self.app, Some(&proxied), &cancel).await;
            if let Ok(all) = self.fleet.with_programs(&cancel, docker) {
                keep_usage(&self.app, all, Some(&stalls), now_unix_f64).await;
            }
        }
    }

    /// The services of this computer that have almost no traffic now, for the state.
    pub fn fill_stalls(&self, state: &mut AppState) -> Result<(), String> {
        let now = self.earnings.stalls().current();
        let now = now.iter().map(serde_json::to_value);
        state.stalls = now.collect::<Result<_, _>>().map_err(|e| e.to_string())?;
        Ok(())
    }
}
