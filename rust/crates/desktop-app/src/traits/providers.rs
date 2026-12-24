//! Typed domain provider traits on [`crate::Engines`] for Wave 1 integration (P1 #9):
//! - [`CatalogProvider`] — supplies catalog metadata for E01, E14, and L10.
//! - [`SchedulerProvider`] — receives post-save notifications when collection intervals or settings change.
//! - [`UpstreamProvider`] — supplies live fleet listener address and handles post-save pairing/upstream changes.

use crate::app::CatalogEntryMeta;
use crate::settings::SaveSettingsOutcome;
use crate::traits::BoxFuture;
use tokio_util::sync::CancellationToken;

/// Supplies the service catalog metadata used by `GetAppState`, `GetSettingsState`,
/// and `notifications` (populated by B19b/B19d in Wave 1).
pub trait CatalogProvider: Send + Sync {
    /// Whether this is a stand-in that does nothing. See `crate::not_ready`.
    fn stand_in(&self) -> bool {
        false
    }
    fn entries(&self) -> Vec<CatalogEntryMeta>;
}

/// Receives settings-change hooks affecting the earnings/collection scheduler (B19d).
pub trait SchedulerProvider: Send + Sync {
    /// Whether this is a stand-in that does nothing. See `crate::not_ready`.
    fn stand_in(&self) -> bool {
        false
    }
    fn on_settings_saved<'a>(
        &'a self,
        outcome: &'a SaveSettingsOutcome,
        collect_interval_minutes: i32,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// Supplies live fleet server listener info and reacts to pairing/upstream changes (B19e).
pub trait UpstreamProvider: Send + Sync {
    /// Whether this is a stand-in that does nothing. See `crate::not_ready`.
    fn stand_in(&self) -> bool {
        false
    }
    /// Return the actual `"host:port"` the fleet API is listening on, or `None` if stopped.
    fn fleet_listen_addr(&self) -> Option<String>;

    /// React to saved settings (for example, stopping upstream when pairing was left).
    fn on_settings_saved<'a>(
        &'a self,
        outcome: &'a SaveSettingsOutcome,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// Honest empty production provider wired until B19b supplies the live catalog.
#[derive(Debug, Default, Clone, Copy)]
pub struct EmptyCatalogProvider;

impl CatalogProvider for EmptyCatalogProvider {
    fn stand_in(&self) -> bool {
        true
    }

    fn entries(&self) -> Vec<CatalogEntryMeta> {
        Vec::new()
    }
}

/// Honest no-op production provider wired until B19d supplies the live scheduler.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSchedulerProvider;

impl SchedulerProvider for NoopSchedulerProvider {
    fn stand_in(&self) -> bool {
        true
    }

    fn on_settings_saved<'a>(
        &'a self,
        _outcome: &'a SaveSettingsOutcome,
        _collect_interval_minutes: i32,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// Honest no-op production provider wired until B19e supplies the live fleet/upstream manager.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopUpstreamProvider;

impl UpstreamProvider for NoopUpstreamProvider {
    fn stand_in(&self) -> bool {
        true
    }

    fn fleet_listen_addr(&self) -> Option<String> {
        None
    }

    fn on_settings_saved<'a>(
        &'a self,
        _outcome: &'a SaveSettingsOutcome,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(any(test, feature = "fakes"))]
mod fake {
    use super::*;
    use std::sync::Mutex;

    /// In-memory fake [`CatalogProvider`].
    #[derive(Default)]
    pub struct FakeCatalogProvider {
        entries: Mutex<Vec<CatalogEntryMeta>>,
    }

    impl FakeCatalogProvider {
        pub fn new(entries: Vec<CatalogEntryMeta>) -> Self {
            Self {
                entries: Mutex::new(entries),
            }
        }

        pub fn set_entries(&self, entries: Vec<CatalogEntryMeta>) {
            if let Ok(mut g) = self.entries.lock() {
                *g = entries;
            }
        }
    }

    impl CatalogProvider for FakeCatalogProvider {
        fn entries(&self) -> Vec<CatalogEntryMeta> {
            self.entries.lock().map(|g| g.clone()).unwrap_or_default()
        }
    }

    /// In-memory fake [`SchedulerProvider`] recording interval/settings callbacks.
    #[derive(Default)]
    pub struct FakeSchedulerProvider {
        calls: Mutex<Vec<(SaveSettingsOutcome, i32)>>,
        fail_with: Mutex<Option<String>>,
    }

    impl FakeSchedulerProvider {
        pub fn calls(&self) -> Vec<(SaveSettingsOutcome, i32)> {
            self.calls.lock().map(|g| g.clone()).unwrap_or_default()
        }

        pub fn set_failure(&self, err: Option<String>) {
            if let Ok(mut g) = self.fail_with.lock() {
                *g = err;
            }
        }
    }

    impl SchedulerProvider for FakeSchedulerProvider {
        fn on_settings_saved<'a>(
            &'a self,
            outcome: &'a SaveSettingsOutcome,
            collect_interval_minutes: i32,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                if let Ok(mut g) = self.calls.lock() {
                    g.push((outcome.clone(), collect_interval_minutes));
                }
                if let Ok(g) = self.fail_with.lock()
                    && let Some(ref err) = *g
                {
                    return Err(err.clone());
                }
                Ok(())
            })
        }
    }

    /// In-memory fake [`UpstreamProvider`] recording fleet listen addr and settings callbacks.
    #[derive(Default)]
    pub struct FakeUpstreamProvider {
        listen_addr: Mutex<Option<String>>,
        calls: Mutex<Vec<SaveSettingsOutcome>>,
        fail_with: Mutex<Option<String>>,
    }

    impl FakeUpstreamProvider {
        pub fn set_listen_addr(&self, addr: Option<String>) {
            if let Ok(mut g) = self.listen_addr.lock() {
                *g = addr;
            }
        }

        pub fn calls(&self) -> Vec<SaveSettingsOutcome> {
            self.calls.lock().map(|g| g.clone()).unwrap_or_default()
        }

        pub fn set_failure(&self, err: Option<String>) {
            if let Ok(mut g) = self.fail_with.lock() {
                *g = err;
            }
        }
    }

    impl UpstreamProvider for FakeUpstreamProvider {
        fn fleet_listen_addr(&self) -> Option<String> {
            self.listen_addr.lock().ok().and_then(|g| g.clone())
        }

        fn on_settings_saved<'a>(
            &'a self,
            outcome: &'a SaveSettingsOutcome,
            _cancel: CancellationToken,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                if let Ok(mut g) = self.calls.lock() {
                    g.push(outcome.clone());
                }
                if let Ok(g) = self.fail_with.lock()
                    && let Some(ref err) = *g
                {
                    return Err(err.clone());
                }
                Ok(())
            })
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
pub use fake::{FakeCatalogProvider, FakeSchedulerProvider, FakeUpstreamProvider};
