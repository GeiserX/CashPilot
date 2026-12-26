//! The remote addresses that an earlier version kept for Activity.
//!
//! It deleted each one after a day, also while Activity was off. This version has no Activity
//! yet, and without this they would stay for good. Nothing else of Activity is deleted.

use crate::Desktop;
use cashpilot_desktop_app::DesktopApp;
use std::sync::Arc;
use std::time::Duration;

/// How long an address is kept (Go `ActivityRawSeconds`, `internal/store/activity.go:78`).
const KEPT_SECS: i64 = 24 * 60 * 60;
/// How long one try waits for another writer. The next round tries again.
const WAIT: Duration = Duration::from_secs(1);

impl Desktop {
    /// At the start and then each round, delete the addresses that are older than a day.
    pub(crate) async fn keep_addresses_one_day(self, _again: bool) {
        let cancel = self.app.cancellation_token();
        let mut tick = self.rounds(true);
        let mut emptied = false;
        let mut failed = false;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                _ = tick.tick() => {}
            }
            let Ok(work) = self.app.running().begin() else {
                return;
            };
            // It can wait for the disk or for another writer. Closing waits until it ends.
            let (app, each_round) = (Arc::clone(&self.app), self.parts.each_round);
            let round = tokio::task::spawn_blocking(move || {
                let _work = work;
                each_round(&app, "addresses");
                let done = delete_old(&app, chrono::Utc::now().timestamp(), &mut emptied);
                (done, emptied)
            });
            let done;
            (done, emptied) = match round.await {
                Ok(round) => round,
                Err(err) if err.is_panic() => std::panic::resume_unwind(err.into_panic()),
                // The runtime ends.
                Err(_) => return,
            };
            if let Err(err) = &done
                && !failed
            {
                eprintln!("cannot delete old remote addresses yet: {err}");
            }
            failed = done.is_err();
        }
    }
}

/// `emptied`: the log of the database holds no deleted address. A reader can keep it from being
/// emptied, and then the next round does that.
fn delete_old(app: &DesktopApp, now: i64, emptied: &mut bool) -> Result<(), String> {
    let before = now - KEPT_SECS;
    app.with_store_mut(|store| {
        let old = "SELECT EXISTS (SELECT 1 FROM activity_dest_raw WHERE window_end < ?1)";
        let old = store
            .connection()
            .query_row(old, [before], |row| row.get::<_, bool>(0));
        if old.map_err(|e| e.to_string())? {
            *emptied = false;
            let on = "PRAGMA secure_delete=ON";
            let on = store.connection().execute_batch(on);
            on.map_err(|e| e.to_string())?;
            let deleted = store.write_within(WAIT, |tx| {
                tx.execute(
                    "DELETE FROM activity_dest_raw WHERE window_end < ?1",
                    [before],
                )?;
                Ok(())
            });
            let _ = store.connection().execute_batch("PRAGMA secure_delete=OFF");
            deleted.map_err(|e| e.to_string())?;
        }
        if !*emptied {
            let empty = "PRAGMA wal_checkpoint(TRUNCATE)";
            let busy = store
                .connection()
                .query_row(empty, [], |row| row.get::<_, i64>(0));
            *emptied = busy.map_err(|e| e.to_string())? == 0;
        }
        Ok(())
    })?
}
