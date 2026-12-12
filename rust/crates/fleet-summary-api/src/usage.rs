use super::{Snapshot, array, flag, round, text};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

#[derive(Serialize)]
struct Container<'a> {
    name: &'a str,
    slug: &'a Value,
    service: &'a Value,
    no_counters: bool,
}

#[derive(Default)]
struct Bucket {
    beats: f64,
    cpu: f64,
    cpu_n: f64,
    mem: f64,
    mem_n: f64,
    rx: Option<u64>,
    tx: Option<u64>,
    seconds: f64,
    lost: bool,
}

fn add<T: Copy>(total: &mut Option<T>, value: Option<T>, sum: impl FnOnce(T, T) -> T) {
    if let Some(v) = value {
        *total = Some(total.map_or(v, |n| sum(n, v)));
    }
}

fn positive(v: &Value) -> bool {
    flag(v) || v.as_u64().is_some_and(|n| n > 0)
}

impl Bucket {
    fn merge(&mut self, row: &Value) {
        let n = |k: &str| row[k].as_f64().unwrap_or_default();
        self.beats += n("beats");
        self.cpu += n("cpu_sum");
        self.cpu_n += n("cpu_n");
        self.mem += n("mem_sum");
        self.mem_n += n("mem_n");
        self.seconds += n("net_seconds");
        add(&mut self.rx, row["rx_bytes"].as_u64(), u64::saturating_add);
        add(&mut self.tx, row["tx_bytes"].as_u64(), u64::saturating_add);
        self.lost |= positive(&row["no_counters"]) || positive(&row["traffic_lost"]);
    }
}

fn point(rows: &BTreeMap<&str, Bucket>) -> Value {
    let full = rows.values().map(|r| r.beats).fold(0.0, f64::max);
    let (mut cpu, mut mem, mut rx, mut tx) = (None, None, None, None);
    let (mut rx_rate, mut tx_rate) = (None, None);
    let (mut cpu_partial, mut memory_partial, mut traffic_partial) = (false, false, false);
    for r in rows.values() {
        let share = if full > 0.0 { r.beats / full } else { 1.0 };
        if r.cpu_n > 0.0 {
            add(&mut cpu, Some(r.cpu / r.cpu_n * share), |a, b| a + b)
        }
        if r.mem_n > 0.0 {
            add(&mut mem, Some(r.mem / r.mem_n * share), |a, b| a + b)
        }
        cpu_partial |= r.cpu_n < r.beats;
        memory_partial |= r.mem_n < r.beats;
        let rate = |bytes: Option<u64>| {
            bytes
                .filter(|_| r.seconds > 0.0)
                .map(|b| b as f64 / r.seconds)
        };
        let (down, up) = (rate(r.rx), rate(r.tx));
        add(&mut rx_rate, down, |a, b| a + b);
        add(&mut tx_rate, up, |a, b| a + b);
        traffic_partial |= r.lost || down.is_none() || up.is_none();
        if down.is_some() && up.is_some() {
            add(&mut rx, r.rx, u64::saturating_add);
            add(&mut tx, r.tx, u64::saturating_add);
        }
    }
    json!({"cpu_percent":cpu.map(|v|round(v,2)),"memory_mb":mem.map(|v|round(v,1)),
        "rx_rate":rx_rate.map(|v|round(v,2)),"tx_rate":tx_rate.map(|v|round(v,2)),
        "rx_bytes":rx,"tx_bytes":tx,"traffic_partial":traffic_partial,
        "cpu_partial":cpu_partial,"memory_partial":memory_partial})
}

impl Snapshot {
    pub fn usage(&self, days: i64, worker_id: Option<i64>, container: Option<&str>) -> Value {
        let days = days.clamp(1, 30);
        let step = if days <= 7 { 3600 } else { 21600 };
        let end = self.now.div_euclid(step) * step;
        let hours: Vec<_> = (0..days * 86400 / step)
            .rev()
            .map(|i| end - i * step)
            .collect();
        let mut workers: Vec<_> = self.workers.iter().filter(|w| !w.phone).collect();
        workers.sort_by_cached_key(|w| text(&w.row["name"]).to_lowercase());
        // The newest slug wins, while a missing counter anywhere in the window sticks.
        let mut rows: Vec<_> = array(&self.raw["usage_hourly"])
            .iter()
            .filter_map(|r| {
                let h = r["hour"].as_i64()?;
                (h >= hours[0]).then_some((
                    r["worker_id"].as_i64()?,
                    r["container"].as_str()?,
                    h,
                    r,
                ))
            })
            .collect();
        rows.sort_by_key(|&(id, name, h, _)| (id, name, h));
        let mut by_worker = HashMap::<i64, BTreeMap<&str, (&Value, bool)>>::new();
        for &(id, name, _, r) in &rows {
            let entry = by_worker
                .entry(id)
                .or_default()
                .entry(name)
                .or_insert((&r["slug"], false));
            entry.0 = &r["slug"];
            entry.1 |= positive(&r["no_counters"]);
        }
        let selected = worker_id
            .filter(|id| workers.iter().any(|w| w.id == *id))
            .or_else(|| {
                workers
                    .iter()
                    .find(|w| by_worker.contains_key(&w.id))
                    .or_else(|| workers.first())
                    .map(|w| w.id)
            });
        let chosen = container.filter(|name| {
            selected
                .and_then(|id| by_worker.get(&id))
                .is_some_and(|c| c.contains_key(*name))
        });
        let mut servers = Vec::with_capacity(workers.len());
        for worker in workers {
            let mut containers = Vec::new();
            for (&name, &(slug, no_counters)) in by_worker.get(&worker.id).into_iter().flatten() {
                let service = self
                    .service(text(slug))
                    .map(|s| &s["name"])
                    .filter(|n| !text(n).is_empty())
                    .unwrap_or(slug);
                containers.push(Container {
                    name,
                    slug,
                    service,
                    no_counters,
                });
            }
            servers.push(json!({
                "worker_id": worker.id,
                "name": worker.name(),
                "status": worker.row["status"],
                "containers": containers
            }));
        }
        let mut merged = HashMap::<i64, BTreeMap<&str, Bucket>>::new();
        for (id, name, h, r) in rows {
            if Some(id) == selected && chosen.is_none_or(|c| c == name) {
                merged
                    .entry(h.div_euclid(step) * step)
                    .or_default()
                    .entry(name)
                    .or_default()
                    .merge(r);
            }
        }
        let points: Vec<_> = hours
            .iter()
            .map(|h| merged.get(h).map(point).unwrap_or_default())
            .collect();
        let mut series = json!({});
        for key in [
            "cpu_percent",
            "memory_mb",
            "rx_rate",
            "tx_rate",
            "rx_bytes",
            "tx_bytes",
            "traffic_partial",
            "cpu_partial",
            "memory_partial",
        ] {
            series[key] = Value::Array(points.iter().map(|p| p[key].clone()).collect());
        }
        json!({"days":days,"step":step,"hours":hours,"servers":servers,"worker_id":selected,"container":chosen,"series":series})
    }
}
