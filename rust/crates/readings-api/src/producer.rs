use std::collections::BTreeMap;

use regex::RegexBuilder;
use serde_json::{Value, json};

use crate::{address, movement_with_history_and_payouts, now, rows, today};

#[derive(Default)]
pub struct Baselines(BTreeMap<(Option<i64>, String, String), (u64, f64)>);

fn total(c: &Value) -> Option<u64> {
    let rx = &c["net_rx_bytes"];
    let tx = &c["net_tx_bytes"];
    if rx.is_null() && tx.is_null() {
        return None;
    }
    let bytes = |v: &Value| {
        if v.is_null() {
            Some(0)
        } else {
            v.as_u64().or_else(|| v.as_str()?.parse().ok())
        }
    };
    bytes(rx)?.checked_add(bytes(tx)?)
}

impl Baselines {
    fn sample(&mut self, slug: &str, containers: &[&Value], seconds: f64) -> &'static str {
        let mut traffic = "unknown";
        let mut seen_by_worker: BTreeMap<Option<i64>, std::collections::BTreeSet<String>> =
            BTreeMap::new();
        for c in containers {
            let wid = c["_worker_id"].as_i64();
            let copy_id = c["container_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| c["name"].as_str().filter(|s| !s.is_empty()))
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "{}:{}",
                        c["proxy_id"].as_i64().unwrap_or(0),
                        c["instance"].as_i64().unwrap_or(1)
                    )
                });
            seen_by_worker
                .entry(wid)
                .or_default()
                .insert(copy_id.clone());
            let Some(bytes) = total(c) else { continue };
            let key = (wid, slug.to_owned(), copy_id);
            let Some((before, time)) = self.0.insert(key, (bytes, seconds)) else {
                continue;
            };
            let elapsed = seconds - time;
            if bytes >= before && (5.0..=900.0).contains(&elapsed) {
                if (bytes - before) as f64 / elapsed >= 2.0 {
                    traffic = "moving";
                } else if traffic == "unknown" {
                    traffic = "silent";
                }
            }
        }
        // Prune stale copies for any (worker, slug) present in this listing,
        // and expire entries older than 1 hour (well above the 900 s window).
        self.0.retain(|(wid, s, copy_id), (_, time)| {
            if seconds - *time > 3600.0 {
                return false;
            }
            if s == slug
                && let Some(active) = seen_by_worker.get(wid)
            {
                return active.contains(copy_id);
            }
            true
        });
        traffic
    }
}

pub(super) fn running(c: &Value) -> bool {
    c["status"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("running"))
}

fn tail_hits(hits: &mut Vec<Value>, logs: &str, signals: &[Value]) {
    if logs.is_empty() {
        return;
    }
    let start = logs.char_indices().rev().nth(199_999).map_or(0, |(i, _)| i);
    for signal in signals.iter().filter(|s| s.is_object()) {
        let state = signal["state"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("failing");
        let window = &signal["window_hours"];
        let hours = window.as_f64().or_else(|| window.as_str()?.parse().ok());
        if state == "account_disabled" || hours.is_some_and(|n| n > 0.0) {
            continue;
        }
        let pattern = signal["pattern"].as_str().unwrap_or_default();
        if RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .is_ok_and(|re| re.is_match(&logs[start..]))
        {
            let means = signal["means"].as_str().unwrap_or_default().trim();
            let means = if means.is_empty() {
                "Matched a declared failure signal."
            } else {
                means
            };
            hits.push(json!({"pattern":pattern,"means":means,"state":state}));
        }
    }
}

fn log_hits(data: &Value, service: &Value, slug: &str, matches: &[&Value], wid: i64) -> Vec<Value> {
    let docker = &service["docker"];
    let mut signals = rows(&docker["health_signals"]);
    if signals.is_empty() {
        signals = rows(&service["health_signals"]);
    }
    let mut hits = Vec::new();
    if signals.is_empty() && matches!(&docker["health_probe"], Value::Null | Value::Bool(false)) {
        return hits;
    }
    for hint in rows(&data["windowed_hints"]) {
        if hint["slug"] != slug || hint["worker_id"] != wid {
            continue;
        }
        let instance = hint["instance"].as_i64().unwrap_or(1);
        if matches.iter().any(|c| {
            c["_worker_id"] == wid
                && running(c)
                && c["instance"].as_i64().filter(|i| *i != 0).unwrap_or(1) == instance
        }) {
            for means in rows(&hint["hints"]).iter().filter_map(Value::as_str) {
                hits.push(json!({"pattern":"","means":means,"state":"failing"}));
            }
        }
    }
    if let Some(logs) = data["logs"][wid.to_string()][slug].as_str() {
        tail_hits(&mut hits, logs, signals);
    }
    hits
}

fn rank(state: &str) -> usize {
    match state {
        "producing" => 0,
        "unknown" => 1,
        "idle" => 2,
        _ => 3,
    }
}

fn assess(
    slug: &str,
    collector: bool,
    earned: Option<bool>,
    hits: Vec<Value>,
    mismatch: Option<String>,
    traffic: &str,
) -> Value {
    let mut reasons = Vec::<String>::new();
    let mut severity = 0;
    for hit in &hits {
        severity = severity.max(rank(hit["state"].as_str().unwrap_or_default()));
        reasons.push(hit["means"].as_str().unwrap_or_default().into());
    }
    if let Some(reason) = mismatch {
        severity = rank("failing");
        reasons.push(reason);
    }
    let (state, reason) = match earned {
        Some(true) => ("producing", "Recorded earnings have moved recently."),
        Some(false) => ("idle", "Recorded earnings have not moved recently."),
        None if collector => ("unknown", "Not enough earnings history yet to judge."),
        None => (
            "unknown",
            "This service has no collector, so CashPilotClub cannot see its earnings. Only declared log signals can say anything about it.",
        ),
    };
    severity = severity.max(rank(state));
    reasons.push(reason.into());
    if traffic == "silent" && earned != Some(true) {
        severity = severity.max(rank("idle"));
        reasons.push("The container has moved essentially no data since the last check. For a bandwidth service that can simply mean nobody is buying right now.".into());
    } else if traffic == "moving" {
        reasons.push("The container is moving data over the network.".into());
        if !collector {
            reasons.push("That does not prove it is earning, only that it is not inert.".into());
        }
    }
    let state = ["producing", "unknown", "idle", "failing"][severity];
    json!({"slug":slug,"state":state,"reasons":reasons,"log_hits":hits,"traffic":traffic})
}

/// Evaluate synthetic observations and advance only the caller's counter baselines.
/// None denotes an unknown catalog slug. An absent inventory means lookup failure.
pub fn producer_state(
    data: &Value,
    slug: &str,
    worker: Option<i64>,
    baselines: &mut Baselines,
) -> Option<Value> {
    let service = &data["services"][slug];
    service.as_object()?;
    let unknown =
        |reason: &str| json!({"slug":slug, "state":"unknown", "reasons":[reason], "log_hits":[]});
    let Some(containers) = data["containers"].as_array() else {
        return Some(unknown(
            "Could not determine whether the container is running, so nothing here is judged.",
        ));
    };
    let matches: Vec<_> = containers
        .iter()
        .filter(|c| {
            c["slug"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| c["service"].as_str())
                == Some(slug)
        })
        .collect();
    let seconds = data["monotonic"].as_f64().unwrap_or_else(|| now(data));
    let traffic = baselines.sample(slug, &matches, seconds);
    if !matches.iter().any(|c| running(c)) {
        return Some(unknown(
            "The container is not running, so there is nothing to judge.",
        ));
    }
    let collector = service["has_collector"] == true;
    let earned = if collector {
        if let Some(precomputed) = data.get("movement") {
            precomputed.as_bool()
        } else {
            let history = data
                .get("balance_history")
                .and_then(Value::as_array)
                .map(Vec::as_slice);
            movement_with_history_and_payouts(
                rows(&data["earnings"]),
                history,
                rows(&data["payouts"]),
                slug,
                today(data),
            )
        }
    } else {
        None
    };
    // Running and traffic are fleet-wide. Only the address and log checks are scoped.
    let mismatch = address::mismatch(data, &matches, worker);
    let hits = worker
        .or_else(|| matches.first()?["_worker_id"].as_i64())
        .map(|wid| log_hits(data, service, slug, &matches, wid))
        .unwrap_or_default();
    Some(assess(slug, collector, earned, hits, mismatch, traffic))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baselines_prune_stale_copies_after_redeploys_and_keep_second_copy() {
        let mut baselines = Baselines::default();
        let c1 =
            json!({"_worker_id": 1, "container_id": "c1", "net_rx_bytes": 100, "net_tx_bytes": 0});
        let c2 =
            json!({"_worker_id": 1, "container_id": "c2", "net_rx_bytes": 200, "net_tx_bytes": 0});
        let c3 =
            json!({"_worker_id": 1, "container_id": "c3", "net_rx_bytes": 300, "net_tx_bytes": 0});
        baselines.sample("storj", &[&c1], 100.0);
        baselines.sample("storj", &[&c2], 110.0);
        baselines.sample("storj", &[&c3], 120.0);
        assert_eq!(
            baselines.0.len(),
            1,
            "two redeploys must leave only the active copy entry"
        );

        let c3_t1 =
            json!({"_worker_id": 1, "container_id": "c3", "net_rx_bytes": 400, "net_tx_bytes": 0});
        let c4_t1 =
            json!({"_worker_id": 1, "container_id": "c4", "net_rx_bytes": 1000, "net_tx_bytes": 0});
        baselines.sample("storj", &[&c3_t1, &c4_t1], 130.0);
        assert_eq!(baselines.0.len(), 2, "second copy must keep its baseline");

        let c3_t2 =
            json!({"_worker_id": 1, "container_id": "c3", "net_rx_bytes": 500, "net_tx_bytes": 0});
        let c4_t2 =
            json!({"_worker_id": 1, "container_id": "c4", "net_rx_bytes": 1100, "net_tx_bytes": 0});
        let traffic = baselines.sample("storj", &[&c3_t2, &c4_t2], 140.0);
        assert_eq!(baselines.0.len(), 2);
        assert_eq!(traffic, "moving");

        // Entries older than one hour expire even when their worker is absent from the listing.
        let w2 =
            json!({"_worker_id": 2, "container_id": "w2c1", "net_rx_bytes": 50, "net_tx_bytes": 0});
        baselines.sample("storj", &[&w2], 140.0);
        assert_eq!(baselines.0.len(), 3);
        baselines.sample("storj", &[&c3_t2, &c4_t2], 140.0 + 3601.0);
        assert_eq!(
            baselines.0.len(),
            2,
            "stale entry older than 1 hour must be pruned"
        );
    }
}
