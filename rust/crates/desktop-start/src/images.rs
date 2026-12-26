//! The updates of the images of the services: once a day, and when the user asks (Go
//! `app_image_updates.go`).

use crate::{Desktop, wait_for};
use cashpilot_desktop_services::image_updates::{app_dir_of, is_due, normalize};
use serde_json::Value;
use tokio::sync::watch;

/// The settings read their card again.
const EVENT: &str = "imageupdates:changed";

impl Desktop {
    /// Look now, whatever the day's look found. What this gives has to be awaited; it is an error
    /// when another look goes on, so nobody reads that one began then.
    pub fn check_images(
        &self,
    ) -> Result<impl Future<Output = Result<(), String>> + Send + use<>, String> {
        let work = self.app.running().begin()?;
        let run = self.services.reserve_image_updates()?;
        let this = self.clone();
        Ok(async move {
            let stop = this.app.cancellation_token();
            let looked = this.services.run_reserved_image_updates(run, true, &stop);
            let looked = looked.await.map(drop);
            this.images_looked_at(&looked);
            drop(work);
            looked
        })
    }

    /// The look of the day, from the hour of the settings on.
    pub(crate) async fn keep_the_images(self, first: watch::Receiver<bool>) {
        let cancel = self.app.cancellation_token();
        if !wait_for(first, &cancel).await {
            return;
        }
        let mut tick = self.rounds(false);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let Ok(_work) = self.app.running().begin() else {
                return;
            };
            // Without Docker, or on one that is not in order yet, nothing can be looked at. The
            // day is not over with that: a later round tries again. Go counts it as the day's.
            let engine = &self.parts.docker.engine;
            if !self.images_due() || !matches!(engine.engine_now(&cancel).await, Ok((_, false))) {
                continue;
            }
            let Ok(run) = self.services.reserve_image_updates() else {
                // The user, or the other process, looks now.
                continue;
            };
            let looked = self
                .services
                .run_reserved_image_updates(run, false, &cancel);
            let looked = looked.await.map(drop);
            self.images_looked_at(&looked);
        }
    }

    /// From the file: the other process can have looked today. The run asks again under its lock.
    fn images_due(&self) -> bool {
        let read = app_dir_of(&self.app).and_then(|dir| {
            let (cfg, _) = cashpilot_desktop_runtime::config::load_config(&dir)?;
            Ok(normalize(cfg.image_updates.as_ref()))
        });
        read.is_ok_and(|settings| is_due(&settings, chrono::Local::now()))
    }

    /// The lock of the run is free here, so the card does not read it as going on.
    fn images_looked_at(&self, looked: &Result<(), String>) {
        if let Err(e) = looked {
            let text = self.services.without_any_secret(e);
            self.app.emit_error("image_updates", &text);
        }
        self.app.emit_changed();
        self.earnings.emit_event(EVENT, Value::Null);
    }
}
