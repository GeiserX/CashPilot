//! Pure usage folding and view building logic.
//!
//! Ported line-for-line from Go `internal/usage/usage.go:32-345`.

use crate::store::{UsageBaseline, UsageHour};
use cashpilot_desktop_app::ContainerInfo;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Maximum age of a counter baseline in seconds before traffic is treated as lost
/// (`internal/usage/usage.go:35`).
pub const MAX_BASELINE_AGE: f64 = 3600.0;

/// Bytes moved between two cumulative readings of the same container.
/// A counter that went backwards means the container restarted, so `current` is the
/// traffic since the restart (`internal/usage/usage.go:40-45`).
pub fn counter_delta(previous: i64, current: i64) -> i64 {
    if current < previous {
        current
    } else {
        current - previous
    }
}

/// Fold one reading of every unit into this hour's rows and the next counter baselines
/// (`internal/usage/usage.go:51-110`).
pub fn fold(
    infos: &[ContainerInfo],
    baselines: &BTreeMap<String, UsageBaseline>,
    now_secs: f64,
) -> (Vec<UsageHour>, BTreeMap<String, UsageBaseline>) {
    let hour = (now_secs.floor() as i64) / 3600 * 3600;
    let mut by_name: HashMap<String, UsageHour> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut next: BTreeMap<String, UsageBaseline> = BTreeMap::new();

    for c in infos {
        if c.slug.is_empty() || c.status != "running" {
            continue;
        }
        let name = if !c.name.is_empty() {
            c.name.as_str()
        } else {
            c.container_id.as_str()
        };
        if name.is_empty() {
            continue;
        }
        if !by_name.contains_key(name) {
            by_name.insert(
                name.to_owned(),
                UsageHour {
                    container: name.to_owned(),
                    hour,
                    ..UsageHour::default()
                },
            );
            order.push(name.to_owned());
        }
        let row = by_name.get_mut(name).expect("inserted above");
        row.slug = c.slug.clone();
        row.beats = 1;
        if c.cpu_known && is_reading(c.cpu_percent) {
            row.cpu_sum = c.cpu_percent;
            row.cpu_n = 1;
        }
        if c.memory_known && is_reading(c.memory_mb) {
            row.mem_sum = c.memory_mb;
            row.mem_n = 1;
        }
        let (Some(rx_u64), Some(tx_u64)) = (c.net_rx_bytes, c.net_tx_bytes) else {
            row.no_counters = 1;
            continue;
        };
        if c.container_id.is_empty() || rx_u64 > i64::MAX as u64 || tx_u64 > i64::MAX as u64 {
            row.no_counters = 1;
            continue;
        }
        let rx = rx_u64 as i64;
        let tx = tx_u64 as i64;
        next.insert(
            c.container_id.clone(),
            UsageBaseline {
                rx,
                tx,
                seen_at: now_secs,
            },
        );
        let Some(prev) = baselines.get(&c.container_id) else {
            continue; // first sight: this reading only becomes the baseline
        };
        let age = now_secs - prev.seen_at;
        if age <= 0.0 {
            continue;
        }
        if age > MAX_BASELINE_AGE {
            row.traffic_lost = 1;
            continue;
        }
        row.rx_bytes = Some(counter_delta(prev.rx, rx));
        row.tx_bytes = Some(counter_delta(prev.tx, tx));
        row.net_seconds = age;
    }

    let rows = order
        .into_iter()
        .filter_map(|name| by_name.remove(&name))
        .collect();
    (rows, next)
}

fn is_reading(v: f64) -> bool {
    !v.is_nan() && !v.is_infinite() && v >= 0.0
}

/// One entry of the container picker (`internal/usage/usage.go:118-123`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageContainer {
    pub name: String,
    pub slug: String,
    pub service: String,
    pub no_counters: bool,
}

/// Data for the three usage charts (`internal/usage/usage.go:129-148`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageView {
    pub days: i32,
    pub step: i64,
    pub hours: Vec<i64>,
    pub containers: Vec<UsageContainer>,
    pub container: String,
    pub cpu_percent: Vec<Option<f64>>,
    pub memory_mb: Vec<Option<f64>>,
    pub rx_rate: Vec<Option<f64>>,
    pub tx_rate: Vec<Option<f64>>,
    pub rx_bytes: Vec<Option<i64>>,
    pub tx_bytes: Vec<Option<i64>>,
    pub traffic_partial: Vec<bool>,
    pub cpu_partial: Vec<bool>,
    pub memory_partial: Vec<bool>,
}

/// Width of one point in seconds for a window of `days` (`internal/usage/usage.go:151-156`).
pub fn step(days: i32) -> i64 {
    if clamp_days(days) <= 7 {
        3600
    } else {
        6 * 3600
    }
}

fn clamp_days(days: i32) -> i32 {
    days.clamp(1, 30)
}

/// First second of the window `build` draws (`internal/usage/usage.go:163-167`).
pub fn since(days: i32, now_unix: i64) -> i64 {
    let days = clamp_days(days);
    let s = step(days);
    now_unix / s * s - (i64::from(days) * 86_400 / s - 1) * s
}

/// Build the usage view for a window of `days` ending `now_unix`, for `container`
/// (`""` or an unseen name means all containers) (`internal/usage/usage.go:171-251`).
pub fn build(rows: &[UsageHour], days: i32, container: &str, now_unix: i64) -> UsageView {
    let days = clamp_days(days);
    let s = step(days);
    let first = since(days, now_unix);
    let n = (i64::from(days) * 86_400 / s) as usize;
    let hours: Vec<i64> = (0..n).map(|i| first + (i as i64) * s).collect();

    let mut seen: BTreeMap<String, UsageContainer> = BTreeMap::new();
    for r in rows {
        if r.hour < first {
            continue;
        }
        let entry = seen
            .entry(r.container.clone())
            .or_insert_with(|| UsageContainer {
                name: r.container.clone(),
                slug: String::new(),
                service: String::new(),
                no_counters: false,
            });
        entry.slug = r.slug.clone();
        entry.no_counters = entry.no_counters || r.no_counters > 0;
    }

    let picked = if seen.contains_key(container) {
        container.to_owned()
    } else {
        String::new()
    };
    let containers: Vec<UsageContainer> = seen.into_values().collect();

    let mut merged: BTreeMap<(i64, String), UsageHour> = BTreeMap::new();
    for r in rows {
        if r.hour < first || (!picked.is_empty() && r.container != picked) {
            continue;
        }
        let key = (r.hour / s * s, r.container.clone());
        match merged.get_mut(&key) {
            None => {
                merged.insert(key, r.clone());
            }
            Some(m) => {
                m.beats += r.beats;
                m.cpu_sum += r.cpu_sum;
                m.cpu_n += r.cpu_n;
                m.mem_sum += r.mem_sum;
                m.mem_n += r.mem_n;
                m.net_seconds += r.net_seconds;
                m.no_counters += r.no_counters;
                m.traffic_lost += r.traffic_lost;
                m.rx_bytes = add_opt_i64(m.rx_bytes, r.rx_bytes);
                m.tx_bytes = add_opt_i64(m.tx_bytes, r.tx_bytes);
            }
        }
    }

    let mut per_point: HashMap<i64, Vec<UsageHour>> = HashMap::new();
    for ((point, _), m) in merged {
        per_point.entry(point).or_default().push(m);
    }

    let mut v = UsageView {
        days,
        step: s,
        hours: hours.clone(),
        containers,
        container: picked,
        cpu_percent: vec![None; n],
        memory_mb: vec![None; n],
        rx_rate: vec![None; n],
        tx_rate: vec![None; n],
        rx_bytes: vec![None; n],
        tx_bytes: vec![None; n],
        traffic_partial: vec![false; n],
        cpu_partial: vec![false; n],
        memory_partial: vec![false; n],
    };

    for (i, h) in hours.iter().enumerate() {
        if let Some(group) = per_point.get(h) {
            fill_point(&mut v, i, group);
        }
    }
    v
}

/// Fill one point of `UsageView` (`internal/usage/usage.go:261-301`).
fn fill_point(v: &mut UsageView, i: usize, group: &[UsageHour]) {
    let full = group.iter().map(|r| r.beats).max().unwrap_or(0);
    let mut cpu: Option<f64> = None;
    let mut mem: Option<f64> = None;
    let mut rx_rate: Option<f64> = None;
    let mut tx_rate: Option<f64> = None;
    let mut rx_bytes: Option<i64> = None;
    let mut tx_bytes: Option<i64> = None;

    for r in group {
        let share = if full > 0 {
            r.beats as f64 / full as f64
        } else {
            1.0
        };
        if r.cpu_n > 0 {
            cpu = add_opt_f64(cpu, r.cpu_sum / (r.cpu_n as f64) * share);
        }
        if r.mem_n > 0 {
            mem = add_opt_f64(mem, r.mem_sum / (r.mem_n as f64) * share);
        }
        if r.cpu_n < r.beats {
            v.cpu_partial[i] = true;
        }
        if r.mem_n < r.beats {
            v.memory_partial[i] = true;
        }
        let rx = rate(r.rx_bytes, r.net_seconds);
        let tx = rate(r.tx_bytes, r.net_seconds);
        if rx.is_none() || tx.is_none() || r.no_counters > 0 || r.traffic_lost > 0 {
            v.traffic_partial[i] = true;
        }
        if let (Some(rx_v), Some(tx_v)) = (rx, tx) {
            rx_rate = add_opt_f64(rx_rate, rx_v);
            tx_rate = add_opt_f64(tx_rate, tx_v);
            rx_bytes = add_opt_i64(rx_bytes, r.rx_bytes);
            tx_bytes = add_opt_i64(tx_bytes, r.tx_bytes);
        }
    }

    v.cpu_percent[i] = round_opt(cpu, 100.0);
    v.memory_mb[i] = round_opt(mem, 10.0);
    v.rx_rate[i] = round_opt(rx_rate, 100.0);
    v.tx_rate[i] = round_opt(tx_rate, 100.0);
    v.rx_bytes[i] = rx_bytes;
    v.tx_bytes[i] = tx_bytes;
}

fn rate(bytes: Option<i64>, seconds: f64) -> Option<f64> {
    let b = bytes?;
    if seconds <= 0.0 {
        return None;
    }
    Some(b as f64 / seconds)
}

fn add_opt_f64(a: Option<f64>, b: f64) -> Option<f64> {
    Some(a.unwrap_or(0.0) + b)
}

fn add_opt_i64(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (cur, None) => cur,
        (None, Some(v)) => Some(v),
        (Some(l), Some(r)) => Some(l + r),
    }
}

fn round_opt(v: Option<f64>, scale: f64) -> Option<f64> {
    v.map(|x| (x * scale).round() / scale)
}
