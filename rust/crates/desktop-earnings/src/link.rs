//! The way back to [`EarningsApp`] for what it is built from.
//!
//! The settings (`Engines::scheduler`) and the live collectors ([`crate::EarningsDeps`]) need
//! the earnings app, but exist before it. They get an [`EarningsLink`], and the shell attaches
//! the app once it is there. The link holds it weakly, because the app owns them.

use crate::collect::{KIND_UNREAD, ProviderError};
use crate::live_collectors::PreviousBalanceFn;
use crate::mysterium::{DetailSaverFn, NodeReaderFn};
use crate::noderead::NodeReadDeps;
use crate::{EarningsApp, store};
use cashpilot_desktop_app::settings::SaveSettingsOutcome;
use cashpilot_desktop_app::{BoxFuture, SchedulerProvider};
use std::sync::{Arc, OnceLock, Weak};
use tokio_util::sync::CancellationToken;

/// See the module. Clones share one app.
#[derive(Clone, Default)]
pub struct EarningsLink(Arc<OnceLock<Weak<EarningsApp>>>);

const NOT_ATTACHED: &str = "the earnings are not available";

impl EarningsLink {
    /// Connect the app. Only the first one counts.
    pub fn attach(&self, earnings: &Arc<EarningsApp>) {
        let _ = self.0.set(Arc::downgrade(earnings));
    }

    fn get(&self) -> Option<Arc<EarningsApp>> {
        self.0.get()?.upgrade()
    }

    /// Reads the nodes of a service ([`EarningsApp::read_nodes`]) for its collector.
    pub fn node_reader(&self, deps: Arc<NodeReadDeps>) -> NodeReaderFn {
        let link = self.clone();
        Arc::new(move |slug| {
            let (link, deps) = (link.clone(), Arc::clone(&deps));
            Box::pin(async move {
                let earnings = link.get().ok_or(NOT_ATTACHED)?;
                earnings.read_nodes(&deps, &slug).await
            })
        })
    }

    /// Saves the breakdown that a collector reads beside the balance.
    pub fn detail_saver(&self) -> DetailSaverFn {
        let link = self.clone();
        Arc::new(move |slug, detail| {
            let earnings = link.get().ok_or(NOT_ATTACHED)?;
            earnings
                .app()
                .with_store_mut(|s| {
                    s.write(|tx| Ok(store::save_service_detail(tx, &slug, &detail)?))
                })?
                .map_err(|e| e.to_string())
        })
    }

    /// The last balance that was read for one Bytelixir account, `None` before the first.
    pub fn previous_balance(&self) -> PreviousBalanceFn {
        const SLUG: &str = "bytelixir";
        let link = self.clone();
        Arc::new(move |selector| {
            let read = || -> Result<Option<f64>, String> {
                let earnings = link.get().ok_or(NOT_ATTACHED)?;
                earnings
                    .app()
                    .with_store_and_key(|s, key| {
                        let conn = s.connection();
                        let Some(id) = store::known_account_id(conn, key, SLUG, selector)? else {
                            return Ok(None);
                        };
                        let last = store::latest_successful_earning(conn, SLUG, Some(&id))?;
                        Ok(last.map(|row| row.balance))
                    })?
                    .map_err(|e: rusqlite::Error| e.to_string())
            };
            read().map_err(|message| ProviderError {
                message,
                kind: KIND_UNREAD.to_owned(),
            })
        })
    }
}

impl SchedulerProvider for EarningsLink {
    /// Go `app.go:1664-1668`: a new interval holds at once. After a leave this computer reads
    /// the balances itself again, so it does that now.
    fn on_settings_saved<'a>(
        &'a self,
        outcome: &'a SaveSettingsOutcome,
        _collect_interval_minutes: i32,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if (outcome.interval_changed || outcome.pairing_left)
                && let Some(earnings) = self.get()
            {
                earnings.start_scheduler();
            }
            Ok(())
        })
    }
}
