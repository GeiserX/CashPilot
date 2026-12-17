//! Worker identity, inventory and account-level observations.

use std::collections::{BTreeMap, BTreeSet};

use cashpilot_contracts::{
    PROTOCOL_VERSION, VersionComparison, compare_protocol, compare_versions,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::{COMMAND_FEATURE, Rejection};

type Object = BTreeMap<String, Value>;

/// Top-level `protocol` field on a heartbeat, deserialized leniently so a
/// malformed value (`"1"`, `-1`, `1.0`, `2^32`, `{}`) triggers a skew warning
/// instead of a 422 rejection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReportedProtocol {
    #[default]
    Missing,
    Valid(u32),
    Malformed,
}

impl<'de> Deserialize<'de> for ReportedProtocol {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(match value {
            Value::Null => Self::Missing,
            Value::Number(num) => match num.as_u64().and_then(|v| u32::try_from(v).ok()) {
                Some(p) => Self::Valid(p),
                None => Self::Malformed,
            },
            _ => Self::Malformed,
        })
    }
}

impl Serialize for ReportedProtocol {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Valid(p) => serializer.serialize_some(p),
            Self::Missing | Self::Malformed => serializer.serialize_none(),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Heartbeat {
    pub name: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub containers: Vec<Object>,
    #[serde(default)]
    pub apps: Vec<Object>,
    #[serde(default)]
    pub system_info: Object,
    pub activity: Option<Object>,
    #[serde(default)]
    pub new_client_id: String,
    #[serde(default)]
    pub protocol: ReportedProtocol,
}

impl Heartbeat {
    pub fn identity(&self) -> Result<&str, Rejection> {
        let id = if self.client_id.is_empty() {
            &self.name
        } else {
            &self.client_id
        };
        if id.is_empty() {
            Err(Rejection::EmptyIdentity)
        } else {
            Ok(id)
        }
    }

    pub fn complete(&self) -> bool {
        let info = &self.system_info;
        let listed = match info.get("containers_listed") {
            None | Some(Value::Null) => !self.containers.is_empty(),
            Some(value) => value.as_bool() == Some(true),
        };
        listed
            && !info.get("proxied").is_some_and(Value::is_null)
            && info.get("proxied_listed") != Some(&Value::Bool(false))
            && info.get("routes_read") != Some(&Value::Bool(false))
    }
}

#[derive(Deserialize)]
pub struct Account {
    pub measured_usd: BTreeMap<String, Option<f64>>,
    pub shared: BTreeSet<String>,
}

#[derive(Debug, Serialize)]
pub struct Earnings {
    pub window_days: u32,
    pub currency: &'static str,
    pub platforms: Vec<Platform>,
    pub total_usd: Option<f64>,
    pub platforms_without_readings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Platform {
    pub slug: String,
    pub usd: Option<f64>,
    pub shared_with_other_workers: bool,
}

fn round_usd(value: f64) -> f64 {
    // Round the original binary float directly, including half-even ties.
    format!("{value:.4}").parse().unwrap_or(value)
}

impl Account {
    pub fn earnings(&self, report: &Heartbeat) -> Option<Earnings> {
        let slugs: BTreeSet<_> = report
            .apps
            .iter()
            .chain(&report.containers)
            .filter_map(|item| item.get("slug")?.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if slugs.is_empty() {
            return None;
        }
        let mut platforms = Vec::with_capacity(slugs.len());
        let mut total: Option<f64> = None;
        let mut missing = Vec::new();
        for slug in slugs {
            let usd = self
                .measured_usd
                .get(slug)
                .copied()
                .flatten()
                .map(round_usd);
            if let Some(amount) = usd {
                total = Some(total.unwrap_or_default() + amount);
            } else {
                missing.push(slug.to_owned());
            }
            platforms.push(Platform {
                slug: slug.to_owned(),
                usd,
                shared_with_other_workers: self.shared.contains(slug),
            });
        }
        Some(Earnings {
            window_days: 30,
            currency: "USD",
            platforms,
            total_usd: total.map(round_usd),
            platforms_without_readings: missing,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Registration {
    pub client_id: String,
    pub complete: bool,
    pub reference_version: Option<String>,
    pub version_skew: bool,
    pub body: Reply,
}

#[derive(Debug, Serialize)]
pub struct Reply {
    pub status: &'static str,
    pub worker_id: u64,
    pub features: Vec<&'static str>,
    pub fleet_exits: Vec<String>,
    pub activity: ActivitySetting,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earnings: Option<Earnings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

pub struct Registry {
    first_id: u64,
    ids: BTreeMap<String, u64>,
    device_types: BTreeMap<u64, String>,
}

fn is_uuid_hex(cid: &str) -> bool {
    cid.len() == 32 && cid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Match 3.x `app/placement.py` `is_android` / `is_desktop` with identical precedence
/// (`is_android` checked before `is_desktop`) and case-sensitive top-level `device_type`.
fn detected_device_type(info: &Object) -> Option<&'static str> {
    let dt = info.get("device_type").and_then(Value::as_str);
    let os_is_android = info
        .get("os")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("android"));
    if dt == Some("android") || os_is_android {
        return Some("android");
    }
    if dt == Some("desktop") {
        return Some("desktop");
    }
    if dt == Some("docker") {
        return Some("docker");
    }
    None
}

impl Registry {
    pub fn new(first_id: u64) -> Self {
        Self {
            first_id,
            ids: BTreeMap::new(),
            device_types: BTreeMap::new(),
        }
    }

    /// Desktop has an independent release track without a reference in this server.
    pub fn receive(
        &mut self,
        report: &Heartbeat,
        ui_version: &str,
        account: &Account,
    ) -> Result<Registration, Rejection> {
        let client_id = report.identity()?.to_owned();
        let info = &report.system_info;
        let worker_id = self.allocate_id(&client_id, detected_device_type(info))?;
        let desktop = info.get("device_type").and_then(Value::as_str) == Some("desktop");
        let reference = (!desktop).then_some(ui_version);
        let reported = info.get("version").and_then(Value::as_str);
        Ok(Registration {
            client_id,
            complete: report.complete(),
            reference_version: reference.map(str::to_owned),
            version_skew: compare_versions(reference, reported) == VersionComparison::Skewed,
            body: Reply {
                status: "ok",
                worker_id,
                features: vec![COMMAND_FEATURE],
                fleet_exits: Vec::new(),
                activity: ActivitySetting::default(),
                earnings: account.earnings(report),
                protocol: None,
                client_id: None,
                warning: None,
            },
        })
    }

    /// Whether a worker row currently exists under `client_id`.
    pub fn has_worker(&self, client_id: &str) -> bool {
        self.ids.contains_key(client_id)
    }

    /// The row id for `client_id`, creating it when absent. An accepted report that names a
    /// recognised type records it, as the 3.x upsert stores the new `system_info`; a report
    /// without one keeps the type already recorded.
    fn allocate_id(
        &mut self,
        client_id: &str,
        device_type: Option<&str>,
    ) -> Result<u64, Rejection> {
        if let Some(&id) = self.ids.get(client_id) {
            if let Some(dt) = device_type {
                self.device_types.insert(id, dt.to_owned());
            }
            return Ok(id);
        }
        let id = self
            .first_id
            .checked_add(self.ids.len() as u64)
            .ok_or(Rejection::InvalidBody)?;
        self.ids.insert(client_id.to_owned(), id);
        if let Some(dt) = device_type {
            self.device_types.insert(id, dt.to_owned());
        }
        Ok(id)
    }

    /// Receive a 4.0 heartbeat using the top-level `protocol` integer for skew detection
    /// and supporting `new_client_id` merges for Android phones and Desktop 3.0.
    ///
    /// Missing `protocol` (3.7 worker, Desktop 2.3) is `Unknown` (no skew warning).
    /// A concrete mismatch sets `version_skew = true` (warn) and never refuses.
    /// `system_info.protocol` is intentionally ignored so there is one source of truth.
    pub fn receive_v4(
        &mut self,
        report: &Heartbeat,
        account: &Account,
    ) -> Result<Registration, Rejection> {
        let old_id = report.identity()?.to_owned();
        let dt = detected_device_type(&report.system_info);
        let mut warning: Option<String> = None;
        let requested_new = !report.new_client_id.is_empty();

        let (effective_id, worker_id) = if requested_new {
            let new_id = &report.new_client_id;
            // "server" is the dashboard's own reserved id: never a merge source.
            let movable = old_id != "server" && is_uuid_hex(new_id) && new_id != &old_id;
            let android_eligible = report.client_id.is_empty() && dt == Some("android") && movable;
            let desktop_eligible = !report.client_id.is_empty() && dt == Some("desktop") && movable;
            if let Some(expected_dt) = if android_eligible {
                Some("android")
            } else if desktop_eligible {
                Some("desktop")
            } else {
                None
            } {
                match (
                    self.ids.get(&old_id).copied(),
                    self.ids.get(new_id).copied(),
                ) {
                    // Lost-reply retry: old is already gone and new exists with matching device_type.
                    (None, Some(existing_new)) => {
                        let stored_dt = self.device_types.get(&existing_new).map(String::as_str);
                        if stored_dt == Some(expected_dt) {
                            (new_id.clone(), existing_new)
                        } else {
                            // Never create a second worker under old_id when a merge is refused.
                            return Err(Rejection::MergeRefused);
                        }
                    }
                    // Zero matches: create a fresh row directly under the uuid.
                    (None, None) => {
                        let wid = self.allocate_id(new_id, Some(expected_dt))?;
                        (new_id.clone(), wid)
                    }
                    // Collision: both old and new already exist.
                    (Some(existing_old), Some(_)) => {
                        warning = Some("merge refused: target client_id already exists".into());
                        (old_id, existing_old)
                    }
                    // Exactly one row under old: merge only if device_type matches.
                    (Some(existing_old), None) => {
                        let stored_dt = self.device_types.get(&existing_old).map(String::as_str);
                        if stored_dt == Some(expected_dt) {
                            self.ids.remove(&old_id);
                            self.ids.insert(new_id.clone(), existing_old);
                            (new_id.clone(), existing_old)
                        } else {
                            warning =
                                Some("merge refused: existing worker device_type mismatch".into());
                            (old_id, existing_old)
                        }
                    }
                }
            } else if let Some(&existing_old) = self.ids.get(&old_id) {
                warning =
                    Some("merge refused: invalid new_client_id or unsupported device_type".into());
                (old_id, existing_old)
            } else {
                return Err(Rejection::MergeRefused);
            }
        } else {
            let wid = self.allocate_id(&old_id, dt)?;
            (old_id, wid)
        };
        let skew = match report.protocol {
            ReportedProtocol::Missing => false,
            ReportedProtocol::Valid(p) => {
                compare_protocol(PROTOCOL_VERSION, Some(p)) == VersionComparison::Skewed
            }
            ReportedProtocol::Malformed => true,
        };
        // 3.x withholds desktop_commands from Android phones. A report without a recognised
        // type falls back to the type recorded for this worker.
        let known_dt = dt.or_else(|| self.device_types.get(&worker_id).map(String::as_str));
        let features = if known_dt == Some("android") {
            Vec::new()
        } else {
            vec![COMMAND_FEATURE]
        };
        Ok(Registration {
            client_id: effective_id.clone(),
            complete: report.complete(),
            reference_version: None,
            version_skew: skew,
            body: Reply {
                status: "ok",
                worker_id,
                features,
                fleet_exits: Vec::new(),
                activity: ActivitySetting::default(),
                earnings: account.earnings(report),
                protocol: Some(PROTOCOL_VERSION),
                client_id: requested_new.then_some(effective_id),
                warning,
            },
        })
    }
}

#[derive(Deserialize, Serialize)]
pub struct WorkerInfo {
    pub name: String,
    pub client_id: String,
    pub docker_available: bool,
    pub ui_connected: bool,
    pub proxied_only: bool,
}

#[derive(Serialize)]
pub struct Status {
    #[serde(flatten)]
    pub worker: WorkerInfo,
    pub container_count: usize,
    pub running_count: usize,
}

impl WorkerInfo {
    pub fn status(self, inventory: Option<&[String]>) -> Status {
        let copies = inventory.unwrap_or_default();
        Status {
            worker: self,
            container_count: copies.len(),
            running_count: copies.iter().filter(|s| s.as_str() == "running").count(),
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct ActivitySetting {
    #[serde(default)]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stored: Option<bool>,
}

#[derive(Default, Serialize)]
pub struct Activity {
    pub enabled: bool,
    pub pending: Option<u64>,
    #[serde(skip)]
    missing_since_setting: Option<u8>,
}

impl Activity {
    pub fn queue(&mut self, sequence: u64) {
        self.pending = Some(sequence);
    }

    /// Only apply received replies. A transport failure cannot acknowledge a window.
    pub fn acknowledge(&mut self, delivered: Option<u64>, setting: Option<ActivitySetting>) {
        const MISSING_REPLIES_OFF: u8 = 3;
        if let Some(setting) = setting {
            self.missing_since_setting = Some(0);
            self.enabled = setting.enabled;
            if self.enabled {
                if setting.stored != Some(false) && delivered == self.pending {
                    self.pending = None;
                }
                return;
            }
        } else if let Some(count) = &mut self.missing_since_setting {
            *count = count.saturating_add(1);
            if *count < MISSING_REPLIES_OFF {
                return;
            }
        }
        self.enabled = false;
        self.pending = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CopyState {
    Listed,
    Pending,
    Inflight,
    Gone,
}

/// One instance per proxied copy. Only the owning worker can trigger a retry.
pub struct Removal {
    worker_id: u64,
    state: CopyState,
    calls: usize,
}

impl Removal {
    pub fn new(worker_id: u64) -> Self {
        Self {
            worker_id,
            state: CopyState::Listed,
            calls: 0,
        }
    }

    pub fn state(&self) -> CopyState {
        self.state
    }

    pub fn calls(&self) -> usize {
        self.calls
    }

    pub fn begin(&mut self) -> Result<(), &'static str> {
        if self.state != CopyState::Listed {
            return Err("copy is not listed");
        }
        self.start_call();
        Ok(())
    }

    fn start_call(&mut self) {
        self.calls += 1;
        self.state = CopyState::Inflight;
    }

    pub fn heartbeat(&mut self, worker_id: u64) {
        if self.worker_id == worker_id && self.state == CopyState::Pending {
            self.start_call();
        }
    }

    pub fn finish(&mut self, code: u16) -> Result<(), &'static str> {
        if self.state != CopyState::Inflight {
            return Err("unsolicited removal reply");
        }
        self.state = match code {
            503 | 504 => CopyState::Pending,
            200 => CopyState::Gone,
            _ => CopyState::Listed,
        };
        Ok(())
    }
}
