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
    observations::{normalize, populate, unparseable_heartbeats},
    text::Registry,
};
use regex::Regex;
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
        // 3.x registers unlabelled families at startup, so only a labelled
        // child takes its first event as `_created`; the rest keep the
        // process start that `render` falls back to.
        if !labels.is_empty() {
            series.created.get_or_insert(now);
        }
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
        if !labels.is_empty() {
            series.created.get_or_insert(now);
        }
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

/// Methods the server routes. 3.x labels the raw method token, so any token a
/// client sends becomes a permanent child; every other token shares one label.
const METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

fn method_label(method: &str) -> &str {
    if METHODS.contains(&method) {
        method
    } else {
        "OTHER"
    }
}

/// The path label of a finished request. Routed requests keep the 3.x label
/// (app/metrics.py:362-373). A 404 is a path no route matched, unless it is
/// exactly a 3.x template (a missing worker or service): 3.x labels those
/// with the raw `/api/...` path, which lets any client add a permanent
/// child per path, so they share the `/{other}` label 3.x gives probe noise.
fn path_label(path: &str, status: u16) -> String {
    static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^/api/(?:(?:services|deploy|stop|restart|remove|compose)/\{slug\}|workers/\{id\})$",
        )
        .unwrap()
    });
    let path = normalize(path);
    // 401 and 403 can answer before routing, and 404 and 405 mean no route
    // took the request, so the path text is still the client's own.
    if matches!(status, 401 | 403 | 404 | 405) && !TEMPLATE.is_match(&path) {
        return "/{other}".into();
    }
    path
}

/// 3.x middleware entry (app/metrics.py:316-322): the scrape itself is not counted.
pub fn http_started(method: &str, path: &str) -> bool {
    if path == "/metrics" {
        return false;
    }
    let method = method_label(method);
    with_live(|reg| reg.series("http_requests_in_progress", &[method]).value += 1.0);
    true
}

/// 3.x middleware exit (app/metrics.py:323-338): count, duration and in-progress.
pub fn http_finished(method: &str, path: &str, status: u16, seconds: f64, now: f64) {
    let method = method_label(method);
    let path = path_label(path, status);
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

/// Record what a fresh database refresh found, once per refresh, in the live
/// registry. 3.x counts an unparseable heartbeat in `_refresh_gauges`
/// (app/metrics.py:415-425), which runs once per `_last_refresh` window, so a
/// cached scrape must not count it again and the counter keeps growing.
pub fn refreshed(snapshot: &Value, now: f64) {
    for id in unparseable_heartbeats(snapshot) {
        inc("worker_heartbeat_unparseable_total", &[&id], 1.0, now);
    }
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

    /// The live registry is process-wide and the test harness runs tests on
    /// several threads, so each test holds this lock for its whole body.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[test]
    fn live_counters_survive_scrapes_and_keep_their_own_created_time() {
        let _serial = serial();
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

    #[test]
    fn unauthenticated_paths_and_methods_cannot_grow_the_registry() {
        let _serial = serial();
        reset();
        for i in 0..200 {
            let path = format!("/api/probe-{i}/x");
            let method = format!("M{i}");
            assert!(http_started(&method, &path));
            http_finished(&method, &path, 404, 0.01, 5.0);
        }
        http_finished("GET", "/api/workers/7", 404, 0.01, 5.0);
        http_finished("GET", "/api/services/x/extra", 404, 0.01, 5.0);
        http_finished("GET", "/api/services/abc", 200, 0.01, 5.0);
        // Refused before dispatch: the auth layer answers before any route matches.
        for (i, status) in [401u16, 403, 405].into_iter().cycle().take(60).enumerate() {
            http_finished("GET", &format!("/api/secret-{i}/x"), status, 0.01, 5.0);
        }
        let text = exposition(&json!({"created_at": 1.0}));
        let totals: Vec<_> = text
            .lines()
            .filter(|l| l.starts_with("cashpilot_http_requests_total{"))
            .collect();
        assert_eq!(totals.len(), 7, "{totals:#?}");
        for line in [
            "cashpilot_http_requests_total{method=\"OTHER\",path=\"/{other}\",status=\"404\"} 200.0\n",
            "cashpilot_http_requests_total{method=\"GET\",path=\"/api/workers/{id}\",status=\"404\"} 1.0\n",
            "cashpilot_http_requests_total{method=\"GET\",path=\"/{other}\",status=\"404\"} 1.0\n",
            "cashpilot_http_requests_total{method=\"GET\",path=\"/api/services/{slug}\",status=\"200\"} 1.0\n",
            "cashpilot_http_requests_in_progress{method=\"OTHER\"} 0.0\n",
        ] {
            assert!(text.contains(line), "missing {line:?} in\n{text}");
        }
        assert!(!text.contains("probe-"));
        assert!(!text.contains("secret-"));
        assert!(text.contains(
            "cashpilot_http_requests_total{method=\"GET\",path=\"/{other}\",status=\"401\"} 20.0\n"
        ));
        assert!(!text.contains("M1"));
        reset();
    }

    #[test]
    fn unlabelled_families_keep_the_process_start_as_created() {
        let _serial = serial();
        reset();
        inc("login_rate_limited_total", &[], 1.0, 100.0);
        observe("collection_duration_seconds", &[], 0.5, 100.0);
        inc("login_attempts_total", &["success"], 1.0, 100.0);
        let text = exposition(&json!({"created_at": 10.0}));
        assert!(
            text.contains("cashpilot_login_rate_limited_created 10.0\n"),
            "{text}"
        );
        assert!(
            text.contains("cashpilot_login_attempts_created{result=\"success\"} 100.0\n"),
            "{text}"
        );
        reset();
    }

    #[test]
    fn unparseable_heartbeats_count_once_per_refresh_not_per_scrape() {
        let _serial = serial();
        reset();
        let snapshot = json!({"created_at": 1.0, "workers": [
            {"name": "w", "client_id": "stable", "status": "online", "last_heartbeat": "invalid"},
            {"name": "ok", "status": "online", "last_heartbeat": "1970-01-01 00:00:10"}
        ]});
        let sample = |n: &str| {
            format!("cashpilot_worker_heartbeat_unparseable_total{{worker=\"stable\"}} {n}\n")
        };
        refreshed(&snapshot, 50.0);
        let first = exposition(&snapshot);
        assert_eq!(
            first,
            exposition(&snapshot),
            "a cached scrape must not recount"
        );
        assert!(first.contains(&sample("1.0")), "{first}");
        assert!(!first.contains("worker=\"ok\"} 1.0"));
        refreshed(&snapshot, 60.0);
        assert!(exposition(&snapshot).contains(&sample("2.0")));
        // A fixed heartbeat keeps the series, as 3.x's registry does.
        let fixed = json!({"created_at": 1.0, "workers": [
            {"name": "w", "client_id": "stable", "status": "online", "last_heartbeat": "1970-01-01 00:00:10"}
        ]});
        refreshed(&fixed, 70.0);
        assert!(exposition(&fixed).contains(&sample("2.0")));
        reset();
    }
}
