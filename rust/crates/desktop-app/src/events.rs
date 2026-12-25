//! D12: Start-failure reporting (`app:error`, `failStart`) and advisory notices (`app:notice`).

use serde::{Deserialize, Serialize};
#[cfg(any(test, feature = "fakes"))]
use std::sync::Mutex;

/// Exact text returned by bound methods before `Startup` finishes.
/// Matches Go `app.go:2726` (`errStillStarting`) and frontend `STILL_STARTING`.
pub const ERR_STILL_STARTING: &str = "app is still starting";

/// The saved settings could not be read, because another process kept them locked.
pub const ERR_SETTINGS_LOCKED: &str = "another program keeps the settings (config.json) locked";

/// Event name emitted on startup or runtime errors (matches Go `app.go:2747`).
pub const EVENT_APP_ERROR: &str = "app:error";
/// Event name emitted on advisory notices (matches Go `app.go:2758`).
pub const EVENT_APP_NOTICE: &str = "app:notice";

/// The screens read the app state again on this one. It has the name that they know already.
pub const EVENT_APP_CHANGED: &str = "release:changed";

/// Structured payload for `app:error` and `app:notice`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", content = "payload")]
pub enum AppEvent {
    #[serde(rename = "app:error")]
    Error { scope: String, error: String },
    #[serde(rename = "app:notice")]
    Notice { scope: String, message: String },
    #[serde(rename = "release:changed")]
    Changed,
}

impl AppEvent {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Error { .. } => EVENT_APP_ERROR,
            Self::Notice { .. } => EVENT_APP_NOTICE,
            Self::Changed => EVENT_APP_CHANGED,
        }
    }
}

/// Sink for events emitted by `DesktopApp` to the frontend (Tauri or test recorder).
pub trait EventSink: Send + Sync {
    fn emit(&self, event: AppEvent);
}

/// No-op event sink used in headless `--daemon` mode (matching Go `app.go:258`).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopEventSink;

impl EventSink for NoopEventSink {
    fn emit(&self, _event: AppEvent) {}
}

/// In-memory recording event sink for tests and Wave 1 crates (`feature = "fakes"`).
#[cfg(any(test, feature = "fakes"))]
#[derive(Debug, Default)]
pub struct RecordingEventSink {
    events: Mutex<Vec<AppEvent>>,
}

#[cfg(any(test, feature = "fakes"))]
impl RecordingEventSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<AppEvent> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.events.lock() {
            g.clear();
        }
    }
}

#[cfg(any(test, feature = "fakes"))]
impl EventSink for RecordingEventSink {
    fn emit(&self, event: AppEvent) {
        if let Ok(mut g) = self.events.lock() {
            g.push(event);
        }
    }
}
