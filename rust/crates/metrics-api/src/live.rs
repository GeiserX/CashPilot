//! Process-wide counters, histograms and the in-progress gauge, fed by the host.
//!
//! 3.x keeps these in one prometheus_client registry for the life of the
//! process (app/metrics.py:44-283) and the `record_*` hooks at
//! app/metrics.py:488-583. Gauges read from the database are not kept here:
//! the scrape fills them from a fresh snapshot, as `_refresh_gauges` does.
//! The host passes the clock, so this module never reads one.
use crate::{
    Kind,
    families::FAMILIES,
    observations::{normalize, populate},
    text::Registry,
};
use serde_json::Value;
use std::sync::{LazyLock, Mutex, PoisonError};

static LIVE: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

fn family(name: &str) -> Option<(&'static str, Kind, usize)> {
    FAMILIES
        .iter()
        .find(|family| family.0 == name)
        .map(|&(name, _, kind, keys)| (name, kind, keys.len()))
}

fn with_live<T>(f: impl FnOnce(&mut Registry) -> T) -> T {
    f(&mut LIVE.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Add `value` to a counter child, creating it at `now` (Unix seconds).
/// Unknown names, a wrong label count and negative increments are ignored.
pub fn inc(name: &str, labels: &[&str], value: f64, now: f64) {
    let Some((name, Kind::Counter, count)) = family(name) else {
        return;
    };
    if labels.len() != count || value < 0.0 || !value.is_finite() {
        return;
    }
    with_live(|reg| {
        let series = reg.series(name, labels);
        series.created.get_or_insert(now);
        series.value += value;
    });
}

/// Record one histogram observation.
pub fn observe(name: &str, labels: &[&str], value: f64, now: f64) {
    let Some((name, Kind::Histogram(bounds), count)) = family(name) else {
        return;
    };
    if labels.len() != count {
        return;
    }
    with_live(|reg| {
        let series = reg.series(name, labels);
        series.created.get_or_insert(now);
        series.observe(bounds, value);
    });
}

/// Set a process gauge such as `collection_last_success_timestamp`.
pub fn set(name: &str, value: f64) {
    let Some((name, Kind::Gauge, 0)) = family(name) else {
        return;
    };
    with_live(|reg| reg.series(name, &[]).value = value);
}

/// 3.x middleware entry (app/metrics.py:316-322): the scrape itself is not counted.
pub fn http_started(method: &str, path: &str) -> bool {
    if path == "/metrics" {
        return false;
    }
    with_live(|reg| reg.series("http_requests_in_progress", &[method]).value += 1.0);
    true
}

/// 3.x middleware exit (app/metrics.py:323-338): count, duration and in-progress.
pub fn http_finished(method: &str, path: &str, status: u16, seconds: f64, now: f64) {
    let path = normalize(path);
    let status = status.to_string();
    inc(
        "http_requests_total",
        &[method, path.as_str(), status.as_str()],
        1.0,
        now,
    );
    observe(
        "http_request_duration_seconds",
        &[method, &path],
        seconds,
        now,
    );
    with_live(|reg| reg.series("http_requests_in_progress", &[method]).value -= 1.0);
}

/// Render the live registry plus a fresh database snapshot.
/// `snapshot["created_at"]` is the process start, the `_created` of the
/// unlabelled counters and histograms that 3.x registers at startup.
pub fn exposition(snapshot: &Value) -> String {
    let mut registry = with_live(|reg| reg.clone());
    populate(&mut registry, snapshot);
    registry.render(snapshot["created_at"].as_f64().unwrap_or_default())
}

#[cfg(test)]
pub(crate) fn reset() {
    with_live(|reg| *reg = Registry::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn live_counters_survive_scrapes_and_keep_their_own_created_time() {
        reset();
        assert!(!http_started("GET", "/metrics"));
        assert!(http_started("GET", "/api/workers/42"));
        http_finished("GET", "/api/workers/42", 200, 0.02, 1000.5);
        inc("login_attempts_total", &["failure"], 1.0, 2000.0);
        inc("login_attempts_total", &["bogus", "extra"], 1.0, 2000.0);
        inc("collection_timeouts_total", &[], -1.0, 2000.0);
        set("collection_last_success_timestamp", 1234.0);
        let first = exposition(&json!({"created_at": 10.0}));
        let second = exposition(&json!({"created_at": 10.0}));
        assert_eq!(first, second, "a scrape must not consume live counters");
        for line in [
            "cashpilot_http_requests_total{method=\"GET\",path=\"/api/workers/{id}\",status=\"200\"} 1.0\n",
            "cashpilot_http_requests_created{method=\"GET\",path=\"/api/workers/{id}\",status=\"200\"} 1000.5\n",
            "cashpilot_http_requests_in_progress{method=\"GET\"} 0.0\n",
            "cashpilot_http_request_duration_seconds_bucket{le=\"0.025\",method=\"GET\",path=\"/api/workers/{id}\"} 1.0\n",
            "cashpilot_login_attempts_total{result=\"failure\"} 1.0\n",
            "cashpilot_login_attempts_created{result=\"failure\"} 2000.0\n",
            "cashpilot_collection_timeouts_total 0.0\n",
            "cashpilot_collection_timeouts_created 10.0\n",
            "cashpilot_collection_last_success_timestamp 1234.0\n",
            "cashpilot_info{title=\"CashPilotClub\",version=\"dev\"} 1.0\n",
        ] {
            assert!(first.contains(line), "missing {line:?} in\n{first}");
        }
        assert!(!first.contains("bogus"));
        assert!(!first.contains("path=\"/metrics\""));
        reset();
    }
}
