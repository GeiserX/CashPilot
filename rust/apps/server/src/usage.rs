//! Per-container hourly CPU, memory, and network usage recorded from worker heartbeats.
//!
//! Port of `app/usage.py:35-140` and `app/database.py:5535-5608` (`record_usage`).

use std::collections::BTreeMap;

use cashpilot_store_server::ServerStore;
use rusqlite::{TransactionBehavior, params};
use serde_json::Value;

/// Heartbeats arrive every 60 s. Past one hour, the baseline is too old to
/// difference against (`app/usage.py:35`).
pub const MAX_BASELINE_AGE_SECONDS: f64 = 3600.0;

/// One heartbeat's reading of one running container (`app/usage.py:58-78`).
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerSample {
    pub name: String,
    pub slug: String,
    pub container_id: String,
    pub cpu_percent: Option<f64>,
    pub memory_mb: Option<f64>,
    pub rx_bytes: Option<i64>,
    pub tx_bytes: Option<i64>,
    pub net_seconds: Option<f64>,
    pub counters: Option<(i64, i64)>,
    pub no_counters: bool,
    pub traffic_lost: bool,
}

/// Bytes moved between two cumulative readings of one container (`app/usage.py:38-55`).
pub fn counter_delta(
    previous: Option<i64>,
    current: Option<i64>,
    seconds_since: Option<f64>,
) -> Option<i64> {
    let cur = current?;
    if cur < 0 {
        return None;
    }
    let (Some(prev), Some(age)) = (previous, seconds_since) else {
        return Some(0);
    };
    if age < 0.0 || age > MAX_BASELINE_AGE_SECONDS {
        return Some(0);
    }
    if cur < prev {
        // Container restarted: the counter began again from zero.
        Some(cur)
    } else {
        Some(cur - prev)
    }
}

fn num(value: Option<&Value>) -> Option<f64> {
    let v = value?;
    if v.is_null() || v.is_boolean() {
        return None;
    }
    let out = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (out.is_finite() && out >= 0.0).then_some(out)
}

fn counter_int(value: Option<&Value>) -> i64 {
    let Some(v) = value else {
        return -1;
    };
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).unwrap_or(-1)
            } else if let Some(f) = n.as_f64() {
                if f.is_finite() && f >= 0.0 && f <= i64::MAX as f64 {
                    f.trunc() as i64
                } else {
                    -1
                }
            } else {
                -1
            }
        }
        Value::Bool(b) => i64::from(*b),
        Value::String(s) => s.trim().parse::<i64>().unwrap_or(-1),
        _ => -1,
    }
}

fn non_empty_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => {
            if crate::placement::truthy(Some(other)) {
                crate::placement::py_str(other)
            } else {
                String::new()
            }
        }
    }
}

/// Per-container usage from one heartbeat, keyed by container name (`app/usage.py:92-140`).
pub fn samples_from_heartbeat(
    containers: &[Value],
    baselines: &BTreeMap<String, (i64, i64, f64)>,
    now: f64,
) -> BTreeMap<String, ContainerSample> {
    let mut out: BTreeMap<String, ContainerSample> = BTreeMap::new();
    for c in containers {
        let Some(obj) = c.as_object() else {
            continue;
        };
        let slug = non_empty_str(obj.get("slug"));
        if slug.is_empty() {
            continue;
        }
        let status = non_empty_str(obj.get("status"));
        if !status.eq_ignore_ascii_case("running") {
            continue;
        }
        let cid = non_empty_str(obj.get("container_id"));
        let raw_name = non_empty_str(obj.get("name"));
        let name = if !raw_name.is_empty() {
            raw_name
        } else {
            cid.clone()
        };
        if name.is_empty() {
            continue;
        }
        let sample = out.entry(name.clone()).or_insert_with(|| ContainerSample {
            name,
            slug,
            container_id: cid.clone(),
            cpu_percent: None,
            memory_mb: None,
            rx_bytes: None,
            tx_bytes: None,
            net_seconds: None,
            counters: None,
            no_counters: false,
            traffic_lost: false,
        });
        sample.cpu_percent = num(obj.get("cpu_percent"));
        sample.memory_mb = num(obj.get("memory_mb"));

        let rx = counter_int(obj.get("net_rx_bytes"));
        let tx = counter_int(obj.get("net_tx_bytes"));
        if cid.is_empty() || rx < 0 || tx < 0 {
            sample.no_counters = true;
            continue;
        }
        sample.counters = Some((rx, tx));
        let Some(&(prev_rx, prev_tx, prev_seen_at)) = baselines.get(&cid) else {
            continue;
        };
        let age = now - prev_seen_at;
        if age <= 0.0 {
            continue;
        }
        if age > MAX_BASELINE_AGE_SECONDS {
            sample.traffic_lost = true;
            continue;
        }
        sample.rx_bytes = counter_delta(Some(prev_rx), Some(rx), Some(age));
        sample.tx_bytes = counter_delta(Some(prev_tx), Some(tx), Some(age));
        sample.net_seconds = Some(age);
    }
    out
}

/// Fold one heartbeat's container readings into this hour's `usage_hourly` and `usage_counters`
/// rows inside a single `BEGIN IMMEDIATE` transaction (`app/database.py:5535-5608`).
pub fn record_usage(
    store: &ServerStore,
    worker_id: i64,
    containers: &[Value],
    now: f64,
) -> rusqlite::Result<()> {
    let hour = (now.floor() as i64).div_euclid(3600) * 3600;
    store.with_connection_mut(|conn| {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut baselines: BTreeMap<String, (i64, i64, f64)> = BTreeMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT container_id, rx_bytes, tx_bytes, seen_at \
                 FROM usage_counters WHERE worker_id = ?1",
            )?;
            let mut rows = stmt.query([worker_id])?;
            while let Some(row) = rows.next()? {
                baselines.insert(row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?));
            }
        }
        let samples = samples_from_heartbeat(containers, &baselines, now);
        {
            let mut hourly_stmt = tx.prepare(
                "INSERT INTO usage_hourly (worker_id, container, hour, slug, beats, cpu_sum, cpu_n, \
                 mem_sum, mem_n, rx_bytes, tx_bytes, net_seconds, no_counters, traffic_lost) \
                 VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
                 ON CONFLICT(worker_id, container, hour) DO UPDATE SET \
                     slug = excluded.slug, \
                     beats = beats + 1, \
                     cpu_sum = cpu_sum + excluded.cpu_sum, \
                     cpu_n = cpu_n + excluded.cpu_n, \
                     mem_sum = mem_sum + excluded.mem_sum, \
                     mem_n = mem_n + excluded.mem_n, \
                     rx_bytes = CASE WHEN excluded.rx_bytes IS NULL THEN rx_bytes \
                                     WHEN COALESCE(rx_bytes, 0) >= 9223372036854775807 - excluded.rx_bytes THEN 9223372036854775807 \
                                     ELSE CAST(COALESCE(rx_bytes, 0) + excluded.rx_bytes AS INTEGER) END, \
                     tx_bytes = CASE WHEN excluded.tx_bytes IS NULL THEN tx_bytes \
                                     WHEN COALESCE(tx_bytes, 0) >= 9223372036854775807 - excluded.tx_bytes THEN 9223372036854775807 \
                                     ELSE CAST(COALESCE(tx_bytes, 0) + excluded.tx_bytes AS INTEGER) END, \
                     net_seconds = net_seconds + excluded.net_seconds, \
                     no_counters = no_counters + excluded.no_counters, \
                     traffic_lost = traffic_lost + excluded.traffic_lost",
            )?;
            let mut counter_stmt = tx.prepare(
                "INSERT INTO usage_counters (worker_id, container_id, rx_bytes, tx_bytes, seen_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(worker_id, container_id) DO UPDATE SET \
                     rx_bytes = excluded.rx_bytes, \
                     tx_bytes = excluded.tx_bytes, \
                     seen_at = excluded.seen_at",
            )?;
            for (name, s) in &samples {
                hourly_stmt.execute(params![
                    worker_id,
                    name,
                    hour,
                    s.slug,
                    s.cpu_percent.unwrap_or(0.0),
                    i64::from(s.cpu_percent.is_some()),
                    s.memory_mb.unwrap_or(0.0),
                    i64::from(s.memory_mb.is_some()),
                    s.rx_bytes,
                    s.tx_bytes,
                    s.net_seconds.unwrap_or(0.0),
                    i64::from(s.no_counters),
                    i64::from(s.traffic_lost),
                ])?;
                if let Some((rx, tx_bytes)) = s.counters
                    && !s.container_id.is_empty()
                {
                    counter_stmt.execute(params![worker_id, s.container_id, rx, tx_bytes, now])?;
                }
            }
        }
        tx.commit()
    })
}

/// Best-effort heartbeat hook (`app/main.py:15358-15362`). Never rejects a heartbeat
/// and logs no private data on error.
pub(crate) fn record_from_heartbeat(
    store: &ServerStore,
    worker_id: i64,
    containers: Option<&[Value]>,
    is_phone: bool,
    now: f64,
) {
    if is_phone {
        return;
    }
    let Some(containers) = containers.filter(|c| !c.is_empty()) else {
        return;
    };
    if let Err(err) = record_usage(store, worker_id, containers, now) {
        eprintln!(
            "Could not record resource usage for worker {worker_id}: {}",
            err.sqlite_error_code()
                .map_or("db_error", |_| "sqlite_error")
        );
    }
}
