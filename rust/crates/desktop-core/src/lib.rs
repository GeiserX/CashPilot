//! Blocking lifecycle for a disposable Desktop dashboard.
#![cfg(not(target_family = "wasm"))]
#![forbid(unsafe_code)]

use cashpilot_dashboard::Dashboard;
use cashpilot_demo::DesktopFixture;

/// Owns one isolated fixture. Run all calls on a blocking worker.
pub struct Core {
    fixture: DesktopFixture,
}

impl Core {
    /// Replay the bundled readings once and reopen the store for queries.
    pub fn start() -> Result<Self, &'static str> {
        Ok(Self {
            fixture: DesktopFixture::new()?,
        })
    }

    /// Read holdings and the calendar from the same store on every refresh.
    pub fn refresh(&mut self) -> Result<Dashboard, &'static str> {
        self.fixture.dashboard()
    }

    /// Close SQLite and remove the temporary directory, reporting cleanup errors.
    pub fn shutdown(self) -> Result<(), &'static str> {
        self.fixture.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_matches_the_native_dashboard_across_calls() {
        fn assert_send<T: Send>() {}
        assert_send::<Core>();

        let expected = cashpilot_demo::desktop_dashboard().unwrap();
        let mut core = Core::start().unwrap();
        let first = core.refresh().unwrap();
        assert_eq!(first.daily.len(), 30);
        assert_eq!(first, expected);
        assert_eq!(core.refresh().unwrap(), first);
        core.shutdown().unwrap();
    }

    #[test]
    fn dropping_one_core_leaves_the_other_running() {
        let mut first = Core::start().unwrap();
        let mut second = Core::start().unwrap();
        let expected = first.refresh().unwrap();
        drop(first);
        assert_eq!(second.refresh().unwrap(), expected);
        second.shutdown().unwrap();
    }
}
