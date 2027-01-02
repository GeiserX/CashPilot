use crate::{Kind, Registry, families::FAMILIES};
use cashpilot_pricing::{Rates, is_points};
use chrono::{DateTime, NaiveDateTime};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

// Snapshots can carry either decoded data or the JSON text used by the DB.
fn decode(value: &Value) -> Value {
    match value {
        Value::String(text) => serde_json::from_str(text).unwrap_or_default(),
        _ => value.clone(),
    }
}

fn heartbeat(text: &str) -> Option<f64> {
    let dt = DateTime::parse_from_rfc3339(text)
        .map(|dt| dt.to_utc())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(&text.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")
                .map(|dt| dt.and_utc())
        })
        .ok()?;
    Some(dt.timestamp_micros() as f64 / 1_000_000.0)
}

fn worker(reg: &mut Registry, row: &Value, now: f64) {
    let name = row["name"].as_str().unwrap_or("worker");
    let status = row["status"].as_str().unwrap_or("unknown");
    reg.series("workers_total", &[status]).value += 1.0;
    // An unparseable heartbeat is counted by `live::refreshed`, once per refresh.
    if let Some(then) = row["last_heartbeat"]
        .as_str()
        .filter(|s| !s.is_empty())
        .and_then(heartbeat)
    {
        reg.series("worker_last_heartbeat_seconds", &[name]).value = now - then;
    }
    let available = decode(&row["system_info"])["docker_available"] == true;
    reg.series("worker_docker_available", &[name]).value = u8::from(available) as f64;
    let containers = if status == "online" {
        decode(&row["containers"])
    } else {
        Value::Null
    };
    reg.series("worker_containers_count", &[name]).value = rows(&containers).count() as f64;
    for item in rows(&containers) {
        let slug = item["slug"].as_str().unwrap_or("unknown");
        let state = item["status"].as_str().unwrap_or("unknown");
        reg.series("container_info", &[slug, name, state]).value = 1.0;
        reg.series("containers_total", &[state, name]).value += 1.0;
        if let (Some(cpu), Some(memory)) =
            (item["cpu_percent"].as_f64(), item["memory_mb"].as_f64())
            && (cpu != 0.0 || memory != 0.0)
        {
            reg.series("container_cpu_percent", &[slug, name]).value = cpu;
            reg.series("container_memory_mb", &[slug, name]).value = memory;
        }
    }
}

/// The `worker` label of each worker whose heartbeat 3.x cannot parse
/// (app/metrics.py:415-425): its `client_id`, else its name.
pub(crate) fn unparseable_heartbeats(data: &Value) -> Vec<String> {
    rows(&data["workers"])
        .filter(|row| {
            row["last_heartbeat"]
                .as_str()
                .is_some_and(|text| !text.is_empty() && heartbeat(text).is_none())
        })
        .map(|row| {
            let name = row["name"].as_str().unwrap_or("worker");
            row["client_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(name)
                .to_owned()
        })
        .collect()
}

pub(crate) fn normalize(path: &str) -> String {
    static SERVICE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(/api/(?:services|deploy|stop|restart|remove|compose))/[^/]+").unwrap()
    });
    static WORKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(/api/workers)/\d+").unwrap());
    if path.starts_with("/static/") {
        return "/static/{file}".into();
    }
    if path != "/"
        && ![
            "/api",
            "/static",
            "/login",
            "/logout",
            "/register",
            "/onboarding",
            "/setup",
            "/metrics",
        ]
        .iter()
        .any(|prefix| path.starts_with(prefix))
    {
        return "/{other}".into();
    }
    let path = SERVICE.replace_all(path, "${1}/{slug}");
    WORKER.replace_all(&path, "${1}/{id}").into_owned()
}

fn inject(reg: &mut Registry, entry: &Value, histogram: bool) {
    let (Some(name), Some(value)) = (entry["name"].as_str(), entry["value"].as_f64()) else {
        return;
    };
    let Some(&(name, _, kind, keys)) = FAMILIES.iter().find(|family| family.0 == name) else {
        return;
    };
    let Some(mut labels) = keys
        .iter()
        .map(|&key| entry["labels"][key].as_str())
        .collect::<Option<Vec<_>>>()
    else {
        return;
    };
    let normalized;
    if let Some(index) = keys.iter().position(|key| *key == "path") {
        if labels[index] == "/metrics" {
            return;
        }
        normalized = normalize(labels[index]);
        labels[index] = &normalized;
    }
    match (kind, histogram) {
        (Kind::Counter, false) if value >= 0.0 => reg.series(name, &labels).value += value,
        (Kind::Histogram(bounds), true) => reg.series(name, &labels).observe(bounds, value),
        _ => {}
    }
}

pub(crate) fn populate(reg: &mut Registry, data: &Value) {
    let version = data["version"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("dev");
    // 3.x app/metrics.py:335-340 labels the Info family with FastAPI's title.
    let title = data["title"].as_str().unwrap_or("CashPilotClub");
    reg.series("info", &[title, version]).value = 1.0;
    for key in [
        "uptime_seconds",
        "collection_last_success_timestamp",
        "collection_platforms_scraped",
        "collection_collectors_configured",
        "notify_last_success_timestamp",
        "services_available_total",
    ] {
        // A key the snapshot leaves out keeps the live value (zero when unset).
        if let Some(value) = data[key].as_f64() {
            reg.series(key, &[]).value = value;
        }
    }
    if let Some(methods) = data["http_requests_in_progress"].as_object() {
        for (method, count) in methods {
            if let Some(n) = count.as_f64() {
                reg.series("http_requests_in_progress", &[method]).value = n;
            }
        }
    }
    for entry in rows(&data["counters"]) {
        inject(reg, entry, false);
    }
    for entry in rows(&data["observations"]) {
        inject(reg, entry, true);
    }
    let now = data["now"].as_f64().unwrap_or_default();
    for row in rows(&data["workers"]) {
        worker(reg, row, now);
    }
    let rates = Rates {
        fiat: serde_json::from_value(data["fiat"].clone()).unwrap_or_default(),
        crypto_usd: serde_json::from_value(data["crypto_usd"].clone()).unwrap_or_default(),
    };
    let mut by_platform = IndexMap::<&str, f64>::new();
    for row in rows(&data["earnings_summary"]) {
        let platform = row["platform"].as_str().unwrap_or("unknown");
        let unit = row["currency"].as_str().unwrap_or("USD");
        let balance = row["balance"].as_f64().unwrap_or_default();
        reg.series("earnings_balance", &[platform, unit]).value = balance;
        if is_points(unit) {
            continue;
        }
        // A stored subtotal can cover just the priced accounts in this holding.
        if let Some(usd) = rates
            .server_to_usd(balance, unit)
            .or_else(|| row["priced_usd"].as_f64())
        {
            *by_platform.entry(platform).or_default() += usd;
        }
    }
    for (platform, usd) in by_platform {
        reg.series("earnings_balance_usd", &[platform]).value = usd;
        reg.series("earnings_total_usd", &[]).value += usd;
    }
    reg.series("services_deployed_total", &[]).value = rows(&data["deployments"]).count() as f64;
    for row in rows(&data["health_scores"]) {
        if let Some(slug) = row["slug"].as_str() {
            if let Some(score) = row["score"].as_f64() {
                reg.series("health_score", &[slug]).value = score;
            }
            if let Some(uptime) = row["uptime_pct"].as_f64() {
                reg.series("health_uptime_percent", &[slug]).value = uptime;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::normalize;
    use crate::exposition;
    use serde_json::json;

    #[test]
    fn normalize_path_matches_3x_table() {
        for (input, expected) in [
            ("/api/services/earnapp", "/api/services/{slug}"),
            ("/api/deploy/honeygain", "/api/deploy/{slug}"),
            ("/api/stop/mystnode", "/api/stop/{slug}"),
            ("/api/restart/traffmonetizer", "/api/restart/{slug}"),
            ("/api/remove/bitping", "/api/remove/{slug}"),
            ("/static/js/app.js", "/static/{file}"),
            ("/api/earnings", "/api/earnings"),
            ("/login", "/login"),
            ("/api/workers/42", "/api/workers/{id}"),
            ("/api/workers/42/command", "/api/workers/{id}/command"),
            ("/api/services/honeygain/stop", "/api/services/{slug}/stop"),
            ("/wp-admin", "/{other}"),
            ("/.env", "/{other}"),
            ("/", "/"),
        ] {
            assert_eq!(normalize(input), expected, "normalize({input:?})");
        }
    }

    #[test]
    fn legacy_last_seen_without_last_heartbeat_does_not_populate_staleness() {
        let text = exposition(&json!({
            "now": 100.0,
            "workers": [
                {
                    "status": "online",
                    "name": "charlie",
                    "last_heartbeat": "1970-01-01 00:01:20",
                    "system_info": "{}",
                    "containers": "[]"
                },
                {
                    "status": "online",
                    "name": "legacy_only",
                    "last_seen": "1970-01-01 00:01:20",
                    "system_info": "{}",
                    "containers": "[]"
                }
            ]
        }));
        assert!(
            text.contains("cashpilot_worker_last_heartbeat_seconds{worker=\"charlie\"} 20.0\n"),
            "charlie heartbeat staleness missing:\n{text}"
        );
        assert!(
            !text.contains("cashpilot_worker_last_heartbeat_seconds{worker=\"legacy_only\"}"),
            "legacy_only without last_heartbeat must not populate staleness gauge:\n{text}"
        );
    }
}
