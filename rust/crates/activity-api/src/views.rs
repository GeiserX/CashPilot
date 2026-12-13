use crate::records::{Records, Sample};
use chrono::DateTime;
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::BTreeMap};

const DAY: i64 = 86_400;

#[derive(Clone, Copy)]
pub enum Period {
    Day,
    Week,
    Month,
}

impl Period {
    pub fn from_days(days: i64) -> Option<Self> {
        match days {
            1 => Some(Self::Day),
            7 => Some(Self::Week),
            30 => Some(Self::Month),
            _ => None,
        }
    }

    fn days(self) -> i64 {
        match self {
            Self::Day => 1,
            Self::Week => 7,
            Self::Month => 30,
        }
    }
}

#[derive(Default)]
struct Point {
    opens: Option<i64>,
    fails: Option<i64>,
    peak: Option<i64>,
}

#[derive(Default)]
struct Container<'a> {
    latest: Option<&'a Sample>,
    points: BTreeMap<i64, Point>,
    dims: BTreeMap<&'a str, BTreeMap<&'a str, i64>>,
}

fn add(total: &mut Option<i64>, n: Option<i64>) {
    // SQL SUM ignores NULL, but an entirely unknown hour stays NULL.
    if let Some(n) = n {
        *total = Some(total.unwrap_or(0).saturating_add(n));
    }
}

impl<'a> Container<'a> {
    fn record(&mut self, row: &'a Sample, period: Period) {
        if self
            .latest
            .is_none_or(|last| last.window_end < row.window_end)
        {
            self.latest = Some(row);
        }
        let t = match period {
            Period::Day => row.window_end,
            // A window ending at exactly 13:00 belongs to the 12:00 hour.
            _ => row.window_end.saturating_sub(1) / 3600 * 3600,
        };
        let point = self.points.entry(t).or_default();
        add(&mut point.opens, row.opens);
        add(&mut point.fails, row.attempt_fails);
        point.peak = point.peak.max(row.est_max);
    }

    fn series(&self) -> Vec<Value> {
        self.points
            .iter()
            .map(|(t, p)| json!([t, p.opens, p.fails, p.peak]))
            .collect()
    }

    fn top(&self, dim: &str, limit: usize) -> Vec<(&'a str, i64)> {
        let mut values: Vec<_> = self
            .dims
            .get(dim)
            .into_iter()
            .flatten()
            .map(|(&k, &n)| (k, n))
            .collect();
        values.sort_by_key(|&(k, n)| (Reverse(n), k));
        values.truncate(limit);
        values
    }

    fn summary(&self, alerts: usize) -> Option<Value> {
        let last = self.latest?;
        Some(json!({
            "container":last.container, "status":last.status, "reason":last.reason,
            "members":Sample::list(&last.members), "network_mode":last.network_mode,
            "listen_ports":Sample::list(&last.listen_ports), "last_window":last.window_end,
            "est_max":last.est_max, "remotes_total":last.remotes_total,
            "truncated":last.truncated.as_bool().unwrap_or_else(|| last.truncated.as_i64().unwrap_or_default() != 0),
            "opens_last":last.opens, "attempt_fails_last":last.attempt_fails,
            "series":self.series(), "top_ports":self.top("port", 5),
            "top_asn":self.top("asn", 5), "top_cc":self.top("cc", 5),
            "classes":self.dims.get("oclass").cloned().unwrap_or_default(),
            "dirs":self.dims.get("dir").cloned().unwrap_or_default(), "alerts":alerts
        }))
    }
}

type Groups<'a> = BTreeMap<i64, BTreeMap<&'a str, Container<'a>>>;

impl Records {
    fn groups(&self, period: Period, only: Option<(i64, &str)>) -> Groups<'_> {
        let since = self.now.saturating_sub(period.days() * DAY);
        let hour = since.saturating_sub(since.rem_euclid(3600));
        let mut groups = Groups::new();
        let include = |id, name: &str| only.is_none_or(|key| key == (id, name));
        for row in &self.activity_samples {
            if row.window_end >= since && include(row.worker_id, &row.container) {
                groups
                    .entry(row.worker_id)
                    .or_default()
                    .entry(&row.container)
                    .or_default()
                    .record(row, period);
            }
        }
        for row in &self.activity_hourly {
            if row.hour >= hour && include(row.worker_id, &row.container) {
                let group = groups
                    .entry(row.worker_id)
                    .or_default()
                    .entry(&row.container)
                    .or_default();
                let total = group
                    .dims
                    .entry(&row.dim)
                    .or_default()
                    .entry(&row.value)
                    .or_default();
                *total = total.saturating_add(row.sightings);
            }
        }
        groups
    }

    fn alerts(&self) -> BTreeMap<(&str, &str), usize> {
        let cutoff = DateTime::from_timestamp(self.now.saturating_sub(DAY), 0)
            .map(|date| date.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default();
        let mut rows: Vec<_> = self.alerts.iter().collect();
        rows.sort_by_key(|a| Reverse(a.id));
        let mut counts = BTreeMap::new();
        for row in rows.into_iter().take(500) {
            if row.kind.starts_with("activity_") && row.created_at >= cutoff {
                let mut parts = row.subject.split(':');
                if let (Some(cid), Some(name)) = (parts.next(), parts.next()) {
                    *counts.entry((cid, name)).or_default() += 1;
                }
            }
        }
        counts
    }

    pub fn summary(&self, period: Period) -> Value {
        let groups = self.groups(period, None);
        let alerts = self.alerts();
        let mut last = BTreeMap::<i64, i64>::new();
        for row in &self.activity_samples {
            last.entry(row.worker_id)
                .and_modify(|t| *t = (*t).max(row.window_end))
                .or_insert(row.window_end);
        }
        let mut workers: Vec<_> = self.workers.iter().filter(|w| !w.android()).collect();
        workers.sort_by_cached_key(|w| {
            (
                w.name.as_deref().unwrap_or("").to_lowercase(),
                w.name.clone(),
                w.id,
            )
        });
        let rows: Vec<_> = workers.into_iter().map(|w| {
            let cid = w.cid();
            let containers: Vec<_> = groups.get(&w.id).into_iter().flatten().filter_map(|(&name, group)| {
                group.summary(alerts.get(&(cid.as_str(), name)).copied().unwrap_or_default())
            }).collect();
            json!({
                "worker_id":w.id, "name":w.name.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| format!("worker {}", w.id)),
                "status":w.status, "enabled":w.enabled(&self.config), "supported":w.supported(),
                "last_window":last.get(&w.id), "round":self.last_status.get(&w.id), "containers":containers
            })
        }).collect();
        json!({"days":period.days(), "now":self.now, "workers":rows, "asn":self.asn})
    }

    pub fn container(&self, id: i64, name: &str, period: Period) -> Option<Value> {
        let worker = self.worker(id)?;
        let mut groups = self.groups(period, Some((id, name)));
        let group = groups
            .remove(&id)
            .and_then(|mut rows| rows.remove(name))
            .unwrap_or_default();
        let dims: BTreeMap<_, _> = group
            .dims
            .keys()
            .map(|&key| (key, group.top(key, 50)))
            .collect();
        let mut raw: Vec<_> = self
            .activity_dest_raw
            .iter()
            .filter(|row| {
                row.worker_id == id
                    && row.container == name
                    && row.window_end >= self.now.saturating_sub(DAY)
            })
            .collect();
        raw.sort_by_key(|row| Reverse((row.window_end, row.seen)));
        raw.truncate(2000);
        Some(json!({
            "worker_id":id, "name":worker.name, "container":name, "days":period.days(),
            "series":group.series(), "dims":dims, "raw":raw, "raw_hours":24
        }))
    }
}
