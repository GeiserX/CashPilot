//! Synthetic table rows and in-memory edits, independent of the HTTP adapter.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::BTreeMap};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Records {
    pub(crate) now: i64,
    pub(crate) workers: Vec<Worker>,
    pub(crate) config: BTreeMap<String, Value>,
    #[serde(alias = "samples")]
    pub(crate) activity_samples: Vec<Sample>,
    #[serde(alias = "dims")]
    pub(crate) activity_hourly: Vec<Dimension>,
    #[serde(alias = "raw")]
    pub(crate) activity_dest_raw: Vec<Destination>,
    pub(crate) alerts: Vec<Alert>,
    pub(crate) last_status: BTreeMap<i64, Round>,
    #[serde(alias = "audit")]
    audit_events: Vec<Audit>,
    pub(crate) asn: Asn,
    pub(crate) refresh: Refresh,
    raw_delete_failed: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Worker {
    pub id: i64,
    pub name: Option<String>,
    pub status: Option<String>,
    client_id: Option<String>,
    system_info: Value,
}

fn decode(value: &Value) -> Value {
    if let Some(text) = value.as_str() {
        serde_json::from_str(text).unwrap_or_default()
    } else {
        value.clone()
    }
}

impl Worker {
    pub fn cid(&self) -> String {
        self.client_id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.id.to_string())
    }

    pub fn supported(&self) -> bool {
        decode(&self.system_info)["features"]
            .as_array()
            .is_some_and(|features| features.iter().any(|feature| feature == "activity"))
    }

    pub fn android(&self) -> bool {
        let info = decode(&self.system_info);
        info["device_type"] == "android"
            || info["os"]
                .as_str()
                .is_some_and(|os| os.trim().eq_ignore_ascii_case("android"))
    }

    fn flag(&self) -> String {
        format!("worker_{}_activity", self.cid())
    }

    pub fn enabled(&self, config: &BTreeMap<String, Value>) -> bool {
        for key in [self.flag(), format!("worker_{}_activity", self.id)] {
            let Some(value) = config.get(&key) else {
                continue;
            };
            if value.is_null() || value.as_bool() == Some(false) || value.as_i64() == Some(0) {
                continue;
            }
            let text = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            if !text.trim().is_empty() {
                return matches!(
                    text.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                );
            }
        }
        false
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Sample {
    pub worker_id: i64,
    pub container: String,
    pub window_end: i64,
    pub status: String,
    pub reason: String,
    pub members: Value,
    pub network_mode: String,
    pub listen_ports: Value,
    pub est_max: Option<i64>,
    pub remotes_total: Option<i64>,
    pub truncated: Value,
    pub opens: Option<i64>,
    pub attempt_fails: Option<i64>,
}

impl Sample {
    pub fn list(value: &Value) -> Value {
        let parsed = decode(value);
        if parsed.is_array() { parsed } else { json!([]) }
    }
}

#[derive(Deserialize)]
pub(crate) struct Dimension {
    pub worker_id: i64,
    pub container: String,
    pub hour: i64,
    pub dim: String,
    pub value: String,
    pub sightings: i64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Destination {
    #[serde(skip_serializing)]
    pub worker_id: i64,
    #[serde(skip_serializing)]
    pub container: String,
    pub window_end: i64,
    dir: String,
    proto: String,
    ip: String,
    port: i64,
    class: String,
    #[serde(default)]
    asn: String,
    #[serde(default)]
    cc: String,
    #[serde(default = "one")]
    pub seen: i64,
}

fn one() -> i64 {
    1
}

#[derive(Deserialize)]
pub(crate) struct Alert {
    #[serde(default)]
    pub id: i64,
    pub kind: String,
    pub subject: String,
    pub created_at: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Round {
    worker_status: String,
    #[serde(default)]
    leftover_probes: Vec<String>,
    window_end: i64,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Audit {
    id: i64,
    created_at: String,
    action: String,
    target: String,
    outcome: String,
    actor: Option<String>,
    actor_uid: Option<i64>,
    worker_id: Option<i64>,
    detail: String,
}

#[derive(Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Asn {
    present: bool,
    age_seconds: Option<i64>,
    rows: Option<i64>,
    pub download_enabled: bool,
}

impl Default for Asn {
    fn default() -> Self {
        Self {
            present: false,
            age_seconds: None,
            rows: None,
            download_enabled: true,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refresh {
    #[default]
    Ok,
    Busy,
    Failed,
}

impl Records {
    pub fn audit(&self, limit: i64) -> Value {
        let mut rows: Vec<_> = self.audit_events.iter().collect();
        rows.sort_by_key(|row| Reverse(row.id));
        rows.truncate(limit.clamp(1, 1000) as usize);
        json!(rows)
    }

    pub(crate) fn worker(&self, id: i64) -> Option<&Worker> {
        self.workers.iter().find(|w| w.id == id && !w.android())
    }
}

/// Changes to one synthetic dataset. Replaying the same fixture must not
/// restore data deleted on an earlier call, even after re-enabling a worker.
#[derive(Default)]
pub struct Changes {
    flags: BTreeMap<String, Value>,
    cleared: BTreeMap<i64, Cleared>,
}

#[derive(Default)]
struct Cleared {
    raw: bool,
    history: bool,
}

impl Changes {
    pub fn apply(&self, records: &mut Records) {
        records.config.extend(self.flags.clone());
        records
            .last_status
            .retain(|id, _| !self.cleared.contains_key(id));
        records
            .activity_dest_raw
            .retain(|r| !self.cleared.get(&r.worker_id).is_some_and(|c| c.raw));
        records
            .activity_samples
            .retain(|r| !self.cleared.get(&r.worker_id).is_some_and(|c| c.history));
        records
            .activity_hourly
            .retain(|r| !self.cleared.get(&r.worker_id).is_some_and(|c| c.history));
    }

    /// Apply this overlay to the input before each edit. None means unknown worker.
    pub fn settings(&mut self, records: &Records, id: i64, enabled: bool) -> Option<Value> {
        let worker = records.worker(id)?;
        self.flags.insert(worker.flag(), json!(enabled.to_string()));
        let deleted = if enabled {
            Some(0)
        } else {
            let clear = self.cleared.entry(id).or_default();
            if records.raw_delete_failed {
                None
            } else {
                clear.raw = true;
                Some(
                    records
                        .activity_dest_raw
                        .iter()
                        .filter(|r| r.worker_id == id)
                        .count(),
                )
            }
        };
        Some(json!({"worker_id":id, "enabled":enabled, "deleted_raw":deleted}))
    }

    pub fn delete(&mut self, records: &Records, id: i64) -> Option<Value> {
        records.worker(id)?;
        let count = records
            .activity_dest_raw
            .iter()
            .filter(|r| r.worker_id == id)
            .count()
            + records
                .activity_samples
                .iter()
                .filter(|r| r.worker_id == id)
                .count()
            + records
                .activity_hourly
                .iter()
                .filter(|r| r.worker_id == id)
                .count();
        self.cleared.insert(
            id,
            Cleared {
                raw: true,
                history: true,
            },
        );
        Some(json!({"worker_id":id, "deleted":count}))
    }
}
