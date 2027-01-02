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

/// Every 3.x route path as its decorator spells it (`@app`/`@router` in app/),
/// the `{id}` spelling `normalize` gives worker routes, and `/static/{file}`.
const ROUTES_3X: &[&str] = &[
    "/",
    "/activity",
    "/api/activity/asn/refresh",
    "/api/activity/container",
    "/api/activity/delete",
    "/api/activity/settings",
    "/api/activity/summary",
    "/api/audit",
    "/api/claims",
    "/api/claims/{slug}/auto",
    "/api/claims/{slug}/check",
    "/api/claims/{slug}/claim",
    "/api/claims/{slug}/log",
    "/api/claims/{slug}/mark",
    "/api/claims/{slug}/resume",
    "/api/collect",
    "/api/collector-alerts",
    "/api/collectors/meta",
    "/api/compose",
    "/api/compose/{slug}",
    "/api/config",
    "/api/config/{slug}",
    "/api/containers",
    "/api/containers/{slug}",
    "/api/containers/{slug}/backup",
    "/api/containers/{slug}/backup/verify",
    "/api/containers/{slug}/deploy",
    "/api/containers/{slug}/deploy-checked",
    "/api/containers/{slug}/image-check",
    "/api/containers/{slug}/instances/{instance}",
    "/api/containers/{slug}/logs",
    "/api/containers/{slug}/restart",
    "/api/containers/{slug}/restore",
    "/api/containers/{slug}/start",
    "/api/containers/{slug}/stop",
    "/api/containers/{slug}/wallet-seed",
    "/api/credentials/health",
    "/api/custom-services",
    "/api/custom-services/{slug}",
    "/api/deploy/{slug}",
    "/api/deploy/{slug}/device-names",
    "/api/deploy/{slug}/device-names/copies",
    "/api/deployments/{slug}",
    "/api/disclosure/coverage",
    "/api/docs",
    "/api/earner-secrets",
    "/api/earnings",
    "/api/earnings/breakdown",
    "/api/earnings/daily",
    "/api/earnings/flatlines",
    "/api/earnings/history",
    "/api/earnings/income.csv",
    "/api/earnings/net",
    "/api/earnings/payouts",
    "/api/earnings/payouts/{payout_id}",
    "/api/earnings/payouts/{payout_id}/confirm",
    "/api/earnings/payouts/{payout_id}/reject",
    "/api/earnings/summary",
    "/api/env-info",
    "/api/exchange-rates",
    "/api/fleet/api-key",
    "/api/fleet/api-key/reveal",
    "/api/fleet/economics",
    "/api/fleet/egress-groups",
    "/api/fleet/enrollment-tokens",
    "/api/fleet/enrollment-tokens/{token_id}",
    "/api/fleet/isolation-guide",
    "/api/fleet/summary",
    "/api/health",
    "/api/health-probes",
    "/api/health/scores",
    "/api/identities",
    "/api/identities/export",
    "/api/identities/reuse/{slug}",
    "/api/identities/{identity_id}",
    "/api/identities/{identity_id}/change",
    "/api/identities/{identity_id}/reveal",
    "/api/image-updates",
    "/api/image-updates/run",
    "/api/import/apply",
    "/api/import/drafts",
    "/api/import/drafts/{slug}",
    "/api/import/drafts/{slug}/deploy",
    "/api/import/preview",
    "/api/ip-checks",
    "/api/ip-scores",
    "/api/ip-scores/refresh",
    "/api/isolation",
    "/api/isolation-check",
    "/api/layers",
    "/api/layers/gvisor-check",
    "/api/mode",
    "/api/node-earnings",
    "/api/notifications",
    "/api/obligations",
    "/api/obligations/{slug}/{rule}",
    "/api/openapi.json",
    "/api/payout-addresses",
    "/api/payout-balances",
    "/api/payout-receipts",
    "/api/payout-registry",
    "/api/payout-registry/{slug}/backup-confirm",
    "/api/payout-registry/{slug}/backup-export",
    "/api/preferences",
    "/api/proxied/{slug}/{proxy_id}",
    "/api/proxied/{slug}/{proxy_id}/deploy",
    "/api/proxied/{slug}/{proxy_id}/logs",
    "/api/proxied/{slug}/{proxy_id}/restart",
    "/api/proxied/{slug}/{proxy_id}/start",
    "/api/proxied/{slug}/{proxy_id}/start-checked",
    "/api/proxied/{slug}/{proxy_id}/stop",
    "/api/proxies",
    "/api/proxies/import",
    "/api/proxies/{proxy_id}",
    "/api/proxies/{proxy_id}/copies",
    "/api/proxies/{proxy_id}/copies/needs",
    "/api/proxies/{proxy_id}/copies/{worker_id}/{slug}",
    "/api/proxies/{proxy_id}/copies/{worker_id}/{slug}/{command}",
    "/api/proxies/{proxy_id}/reset-usage",
    "/api/proxies/{proxy_id}/test",
    "/api/proxy-test",
    "/api/reminders/tax-export/done",
    "/api/remove/{slug}",
    "/api/restart/{slug}",
    "/api/restore",
    "/api/restore/upload",
    "/api/runtimes",
    "/api/secure-vm/selftest",
    "/api/services",
    "/api/services/available",
    "/api/services/deployed",
    "/api/services/{slug}",
    "/api/services/{slug}/deploy-risk",
    "/api/services/{slug}/disclosure",
    "/api/services/{slug}/drift/ignore",
    "/api/services/{slug}/logs",
    "/api/services/{slug}/payout-progress",
    "/api/services/{slug}/per-node-earnings",
    "/api/services/{slug}/preflight",
    "/api/services/{slug}/producer-state",
    "/api/services/{slug}/restart",
    "/api/services/{slug}/start",
    "/api/services/{slug}/stop",
    "/api/services/{slug}/test-credentials",
    "/api/services/{slug}/wallet-seed/reveal",
    "/api/settings/earner-secrets",
    "/api/settings/encryption-key",
    "/api/settings/encryption-key/remove-data-copy",
    "/api/settings/encryption-key/reveal",
    "/api/star-prompt",
    "/api/status",
    "/api/stop/{slug}",
    "/api/supporter-key",
    "/api/update",
    "/api/update-info",
    "/api/update-status",
    "/api/update/info",
    "/api/update/self",
    "/api/usage",
    "/api/users",
    "/api/users/me/password",
    "/api/users/{user_id}",
    "/api/users/{user_id}/password",
    "/api/workers",
    "/api/workers/earnings-import",
    "/api/workers/heartbeat",
    "/api/workers/retire",
    "/api/workers/{id}",
    "/api/workers/{id}/command",
    "/api/workers/{id}/earner-secrets",
    "/api/workers/{id}/gvisor-check",
    "/api/workers/{id}/isolation",
    "/api/workers/{id}/isolation-check",
    "/api/workers/{id}/runtime-choice",
    "/api/workers/{id}/secure-vm/commands",
    "/api/workers/{id}/secure-vm/selftest",
    "/api/workers/{worker_id}",
    "/api/workers/{worker_id}/command",
    "/api/workers/{worker_id}/earner-secrets",
    "/api/workers/{worker_id}/gvisor-check",
    "/api/workers/{worker_id}/isolation",
    "/api/workers/{worker_id}/isolation-check",
    "/api/workers/{worker_id}/runtime-choice",
    "/api/workers/{worker_id}/secure-vm/commands",
    "/api/workers/{worker_id}/secure-vm/selftest",
    "/apply",
    "/catalog",
    "/fleet",
    "/import",
    "/login",
    "/logout",
    "/metrics",
    "/onboarding",
    "/payouts",
    "/preview",
    "/register",
    "/settings",
    "/setup",
    "/static/{file}",
];

/// The path label of a finished request. Routed requests keep the 3.x label
/// (app/metrics.py:362-373). Any answer that is not a success (300 and
/// above) can come for a path no route serves: the Rust auth layer answers
/// unknown paths before routing (401 for the API, a 303 to /login for pages),
/// and a handler can reject a made-up id. Its path may then be the client's
/// own text, so it keeps the path only when the folded path is exactly a 3.x
/// route, a 3.x template, or the `/metrics/` slash redirect. Any other path
/// shares the `/{other}` label 3.x gives probe noise, so no client can add a
/// permanent child per path.
fn path_label(path: &str, status: u16) -> String {
    static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^/api/(?:(?:services|deploy|stop|restart|remove|compose)/\{slug\}|workers/\{id\})$",
        )
        .unwrap()
    });
    let path = normalize(path);
    if status >= 300
        && path != "/metrics/"
        && !TEMPLATE.is_match(&path)
        && !ROUTES_3X.contains(&path.as_str())
    {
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
        // A handler error on a made-up id, and a 501 on a made-up path.
        for i in 0..30 {
            http_finished(
                "POST",
                &format!("/api/earnings/payouts/p-{i}/confirm"),
                422,
                0.01,
                5.0,
            );
            http_finished("GET", &format!("/api/probe-{i}"), 501, 0.01, 5.0);
        }
        // An anonymous page request on a made-up path gets a 303 to /login.
        for i in 0..30 {
            http_finished("GET", &format!("/login-{i}"), 303, 0.01, 5.0);
        }
        // A refusal on a real 3.x route keeps its path.
        http_finished("GET", "/api/identities", 401, 0.01, 5.0);
        let text = exposition(&json!({"created_at": 1.0}));
        let totals: Vec<_> = text
            .lines()
            .filter(|l| l.starts_with("cashpilot_http_requests_total{"))
            .collect();
        assert_eq!(totals.len(), 11, "{totals:#?}");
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
        assert!(!text.contains("p-1") && !text.contains("probe-1"));
        assert!(!text.contains("login-"));
        assert!(text.contains(
            "cashpilot_http_requests_total{method=\"GET\",path=\"/{other}\",status=\"303\"} 30.0\n"
        ));
        assert!(text.contains(
            "cashpilot_http_requests_total{method=\"GET\",path=\"/api/identities\",status=\"401\"} 1.0\n"
        ));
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

    #[test]
    fn earner_secrets_routes_keep_their_path_label_on_non_2xx() {
        let _serial = serial();
        reset();
        http_finished("GET", "/api/earner-secrets", 401, 0.01, 5.0);
        http_finished("POST", "/api/workers/42/earner-secrets", 403, 0.01, 5.0);
        let text = exposition(&json!({"created_at": 1.0}));
        for line in [
            "cashpilot_http_requests_total{method=\"GET\",path=\"/api/earner-secrets\",status=\"401\"} 1.0\n",
            "cashpilot_http_requests_total{method=\"POST\",path=\"/api/workers/{id}/earner-secrets\",status=\"403\"} 1.0\n",
        ] {
            assert!(text.contains(line), "missing {line:?} in\n{text}");
        }
        assert!(
            !text.contains("path=\"/{other}\""),
            "known earner-secrets routes must not fold to /{{other}}:\n{text}"
        );
        reset();
    }
}
