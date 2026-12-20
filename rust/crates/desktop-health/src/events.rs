//! Runtime event recording (D11) and `HealthScores` over `runtime_events` reusing
//! `cashpilot_reading_health::HealthCounts`.
//!
//! Ported line-for-line from Go `app.go:320-326`, `internal/runtime/native.go:125-130,194-221,695-744`,
//! and `internal/store/store.go:662-666,960-1028`.

use cashpilot_desktop_app::DesktopApp;
use cashpilot_reading_health::HealthCounts;
use cashpilot_store_desktop::Store;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Event names written to `runtime_events` by the native supervisor (`internal/runtime/native.go:699,708,742`).
pub const EVENT_PROCESS_ERROR: &str = "process_error";
pub const EVENT_RESTART_ERROR: &str = "restart_error";
pub const EVENT_RESTARTED: &str = "restarted";
pub const EVENT_HEALTH_UP: &str = "health_up";
pub const EVENT_HEALTH_DOWN: &str = "health_down";

/// Detail string recorded on an autonomous native supervisor respawn (`internal/runtime/native.go:742`).
pub const DETAIL_NATIVE_RESPAWN: &str = "native supervisor respawn";

/// One stored row in `runtime_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeEvent {
    pub id: i64,
    pub slug: String,
    pub event: String,
    pub detail: String,
    pub created_at: String,
}

/// Per-service health score computed from `runtime_events` (`internal/store/store.go:960-1028`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopHealthScore {
    pub score: i32,
    pub uptime_percent: f64,
    pub samples: u64,
    pub restarts: u64,
    pub crashes: u64,
    pub stops: u64,
}

/// Sink for native supervisor and runtime lifecycle events (`internal/runtime/native.go:198`).
pub trait EventRecorder: Send + Sync {
    fn record_event(&self, slug: &str, event: &str, detail: &str);
}

/// Insert one event row into `runtime_events` with UTC `datetime('now')`
/// (`internal/store/store.go:662-666`).
pub fn record_runtime_event(
    store: &mut Store,
    slug: &str,
    event: &str,
    detail: &str,
) -> cashpilot_store_desktop::Result<()> {
    store.write(|tx| {
        tx.execute(
            "INSERT INTO runtime_events(slug, event, detail, created_at) VALUES(?1, ?2, ?3, datetime('now'))",
            params![slug, event, detail],
        )?;
        Ok(())
    })
}

/// List recent `runtime_events` for `slug` (or all slugs when `slug` is empty), newest first.
pub fn list_runtime_events(
    store: &Store,
    slug: &str,
    limit: usize,
) -> cashpilot_store_desktop::Result<Vec<RuntimeEvent>> {
    let mut out = Vec::new();
    if slug.is_empty() {
        let mut stmt = store.connection().prepare(
            "SELECT id, slug, event, detail, created_at FROM runtime_events ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(RuntimeEvent {
                id: r.get(0)?,
                slug: r.get(1)?,
                event: r.get(2)?,
                detail: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?;
        for r in rows {
            out.push(r?);
        }
    } else {
        let mut stmt = store.connection().prepare(
            "SELECT id, slug, event, detail, created_at FROM runtime_events WHERE slug = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![slug, limit as i64], |r| {
            Ok(RuntimeEvent {
                id: r.get(0)?,
                slug: r.get(1)?,
                event: r.get(2)?,
                detail: r.get(3)?,
                created_at: r.get(4)?,
            })
        })?;
        for r in rows {
            out.push(r?);
        }
    }
    Ok(out)
}

/// Compute 0–100 health scores from `runtime_events` over the last `days` days, reusing
/// `cashpilot_reading_health::HealthCounts` (`internal/store/store.go:978-1028`).
pub fn health_scores(
    store: &Store,
    days: i32,
) -> cashpilot_store_desktop::Result<BTreeMap<String, DesktopHealthScore>> {
    let window = format!("-{days} days");
    let mut stmt = store.connection().prepare(
        "SELECT slug, \
         SUM(CASE WHEN event = 'restarted' THEN 1 ELSE 0 END) AS restarts, \
         SUM(CASE WHEN event LIKE '%\\_error' ESCAPE '\\' OR event = 'missing_from_runtime' THEN 1 ELSE 0 END) AS crashes, \
         SUM(CASE WHEN event = 'stopped' THEN 1 ELSE 0 END) AS stops, \
         SUM(CASE WHEN event = 'health_up' THEN 1 ELSE 0 END) AS ups, \
         SUM(CASE WHEN event = 'health_down' THEN 1 ELSE 0 END) AS downs \
         FROM runtime_events \
         WHERE strftime('%Y-%m-%dT%H:%M:%f', created_at) >= strftime('%Y-%m-%dT%H:%M:%f', datetime('now', ?1)) \
         GROUP BY slug",
    )?;
    let mut rows = stmt.query(params![window])?;
    let mut out = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let slug: String = row.get(0)?;
        let restarts: i64 = row.get(1)?;
        let crashes: i64 = row.get(2)?;
        let stops: i64 = row.get(3)?;
        let ups: i64 = row.get(4)?;
        let downs: i64 = row.get(5)?;
        let counts = HealthCounts {
            restarts: restarts.max(0) as u64,
            crashes: crashes.max(0) as u64,
            stops: stops.max(0) as u64,
            uptime_checks: ups.max(0) as u64,
            total_checks: (ups + downs).max(0) as u64,
        };
        out.insert(slug, desktop_score_from_counts(counts));
    }
    Ok(out)
}

/// Convert [`HealthCounts`] to Go Desktop's exact integer score and rounded uptime%
/// (`internal/store/store.go:1009-1022,1047`).
pub fn desktop_score_from_counts(counts: HealthCounts) -> DesktopHealthScore {
    let event_score = (100i64
        - 5 * counts.restarts as i64
        - 20 * counts.crashes as i64
        - 2 * counts.stops as i64)
        .clamp(0, 100);
    let (score, uptime_percent) = if counts.total_checks > 0 {
        let uptime = (counts.uptime_checks as f64) / (counts.total_checks as f64) * 100.0;
        let blended = (0.4 * (event_score as f64) + 0.6 * uptime).round() as i64;
        // Go `round1(uptime)` = `math.Round(v*10)/10` (half away from zero, `store.go:1047`),
        // NOT ties-to-even (`format!("{:.1}")`).
        let rounded_uptime = (uptime * 10.0).round() / 10.0;
        (blended.clamp(0, 100) as i32, rounded_uptime)
    } else {
        (event_score as i32, 0.0)
    };
    DesktopHealthScore {
        score,
        uptime_percent,
        samples: counts.total_checks,
        restarts: counts.restarts,
        crashes: counts.crashes,
        stops: counts.stops,
    }
}

/// [`EventRecorder`] backed by [`DesktopApp`]'s SQLite store (`app.go:325`).
pub struct AppEventRecorder {
    app: Arc<DesktopApp>,
}

impl AppEventRecorder {
    pub fn new(app: Arc<DesktopApp>) -> Self {
        Self { app }
    }
}

impl EventRecorder for AppEventRecorder {
    fn record_event(&self, slug: &str, event: &str, detail: &str) {
        let _ = self
            .app
            .with_store_mut(|store| record_runtime_event(store, slug, event, detail));
    }
}

/// Typed exit outcome of a supervised native process (`internal/runtime/native.go:212-221`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitOutcome {
    /// Clean exit with status 0.
    Clean,
    /// Non-zero exit code (or 0, which formats as clean).
    Code(i32),
    /// Terminated by OS signal (e.g. `"killed"`, `"terminated"`), formatted like Go `ProcessState.String()`.
    Signal(String),
    /// Other wait error message.
    Error(String),
}

/// Format an [`ExitOutcome`] for `runtime_events.detail` (`internal/runtime/native.go:212-221`).
pub fn exit_detail_outcome(outcome: &ExitOutcome) -> String {
    match outcome {
        ExitOutcome::Clean | ExitOutcome::Code(0) => "exited cleanly (status 0)".to_owned(),
        ExitOutcome::Code(code) => format!("exited: exit status {code}"),
        ExitOutcome::Signal(sig) => format!("exited: signal: {sig}"),
        ExitOutcome::Error(err) => format!("exited: {err}"),
    }
}

/// Format a supervised process exit for `runtime_events.detail`
/// (`internal/runtime/native.go:212-221`).
pub fn exit_detail(exit_status: Option<i32>, error_text: Option<&str>) -> String {
    match (exit_status, error_text) {
        (Some(0), None) | (None, None) => exit_detail_outcome(&ExitOutcome::Clean),
        (Some(code), None) => exit_detail_outcome(&ExitOutcome::Code(code)),
        (_, Some(err)) => exit_detail_outcome(&ExitOutcome::Error(err.to_owned())),
    }
}

/// D11: Native supervisor lifecycle event emitter with `set_event_recorder`
/// (`app.go:320-326`, `internal/runtime/native.go:194-221,695-744`).
#[derive(Default)]
pub struct NativeEventEmitter {
    recorder: Mutex<Option<Arc<dyn EventRecorder>>>,
}

impl NativeEventEmitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wire the lifecycle-event sink (`internal/runtime/native.go:198-200`).
    pub fn set_event_recorder(&self, recorder: Arc<dyn EventRecorder>) {
        if let Ok(mut g) = self.recorder.lock() {
            *g = Some(recorder);
        }
    }

    /// Emit a raw event if a recorder is wired (`internal/runtime/native.go:203-207`).
    pub fn emit(&self, slug: &str, event: &str, detail: &str) {
        let rec = self.recorder.lock().ok().and_then(|g| g.clone());
        if let Some(r) = rec {
            r.record_event(slug, event, detail);
        }
    }

    /// Record an unexpected process exit (`internal/runtime/native.go:699`).
    pub fn emit_process_crash(
        &self,
        slug: &str,
        exit_status: Option<i32>,
        error_text: Option<&str>,
    ) {
        self.emit(
            slug,
            EVENT_PROCESS_ERROR,
            &exit_detail(exit_status, error_text),
        );
    }

    /// Record an unexpected process exit from a typed [`ExitOutcome`] (including signal deaths).
    pub fn emit_process_crash_outcome(&self, slug: &str, outcome: &ExitOutcome) {
        self.emit(slug, EVENT_PROCESS_ERROR, &exit_detail_outcome(outcome));
    }

    /// Record the supervisor giving up after `max_restarts` (`internal/runtime/native.go:704-708`).
    pub fn emit_restart_gave_up(&self, slug: &str, max_restarts: usize, last_err: Option<&str>) {
        let mut detail = format!("gave up after {max_restarts} restarts");
        if let Some(err) = last_err
            && !err.is_empty()
        {
            detail.push_str(": ");
            detail.push_str(err);
        }
        self.emit(slug, EVENT_RESTART_ERROR, &detail);
    }

    /// Record an autonomous respawn (`internal/runtime/native.go:742`).
    pub fn emit_respawn(&self, slug: &str) {
        self.emit(slug, EVENT_RESTARTED, DETAIL_NATIVE_RESPAWN);
    }

    /// Record a per-cycle health-up sample (`app.go:2389`).
    pub fn emit_health_up(&self, slug: &str) {
        self.emit(slug, EVENT_HEALTH_UP, "");
    }

    /// Record a per-cycle health-down sample (`app.go:2391`).
    pub fn emit_health_down(&self, slug: &str) {
        self.emit(slug, EVENT_HEALTH_DOWN, "");
    }
}
