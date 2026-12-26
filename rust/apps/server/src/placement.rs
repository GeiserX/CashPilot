//! Where each service runs, from the workers' last heartbeats: a port of the
//! parts of 3.x `app/placement.py` (and `app/proxies.py` routed entries) the
//! server routes need.

use chrono::{DateTime, NaiveDateTime, Utc};
use rusqlite::Connection;
use serde_json::Value;

use crate::pycompat::PyVal;

/// How long a deployment may be missing before it counts (3.x `MISSING_GRACE`).
pub const MISSING_GRACE_SECONDS: i64 = 30 * 60;
/// A Docker worker is offline after three missed heartbeats (3.x constants.py:97).
pub const STALE_WORKER_SECONDS: i64 = 180;

/// One `workers` row as 3.x `database.list_workers` returns it.
#[derive(Clone, Debug, PartialEq)]
pub struct Worker {
    pub id: i64,
    pub name: Option<String>,
    pub client_id: Option<String>,
    pub status: Option<String>,
    pub last_heartbeat: Option<String>,
    pub containers: Option<String>,
    pub apps: Option<String>,
    pub system_info: Option<String>,
    // Preserve the original columns for the transaction's byte-for-byte reread.
    pub info: Value,
    pub listed: Vec<Value>,
    pub applications: Vec<Value>,
}

pub const WORKER_COLUMNS: &str =
    "id, name, client_id, status, last_heartbeat, containers, apps, system_info";

impl Worker {
    pub fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let containers: Option<String> = row.get(5)?;
        let apps: Option<String> = row.get(6)?;
        let system_info: Option<String> = row.get(7)?;
        Ok(Self {
            listed: decode_list(containers.as_deref())?,
            applications: decode_list(apps.as_deref())?,
            info: decode_info(system_info.as_deref())?,
            id: row.get(0)?,
            name: row.get(1)?,
            client_id: row.get(2)?,
            status: row.get(3)?,
            last_heartbeat: row.get(4)?,
            containers,
            apps,
            system_info,
        })
    }

    /// Read routes follow 3.x and degrade a malformed inventory row to an empty
    /// list/object. SQL and column errors still fail the whole query.
    pub fn from_read_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let containers: Option<String> = row.get(5)?;
        let apps: Option<String> = row.get(6)?;
        let system_info: Option<String> = row.get(7)?;
        Ok(Self {
            listed: decode_list_lossy(containers.as_deref()),
            applications: decode_list_lossy(apps.as_deref()),
            info: decode_info_lossy(system_info.as_deref()),
            id: row.get(0)?,
            name: row.get(1)?,
            client_id: row.get(2)?,
            status: row.get(3)?,
            last_heartbeat: row.get(4)?,
            containers,
            apps,
            system_info,
        })
    }

    pub fn online(&self) -> bool {
        self.status.as_deref() == Some("online")
    }

    /// `w.get("name") or str(w.get("id"))`.
    pub fn label(&self) -> String {
        match self.name.as_deref() {
            Some(n) if !n.is_empty() => n.to_owned(),
            _ => self.id.to_string(),
        }
    }
}

/// Strict inventory for forget, scoped to the rows the transaction will recheck.
pub fn list_workers(conn: &Connection, scope: Option<i64>) -> rusqlite::Result<Vec<Worker>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {WORKER_COLUMNS} FROM workers WHERE ?1 IS NULL OR id = ?1 ORDER BY name"
    ))?;
    stmt.query_map([scope], Worker::from_row)?.collect()
}

/// Read-route variant of [`list_workers`]. Per-row JSON corruption follows
/// 3.x's `_safe_json`/`placement._json` fallback, while SQL errors propagate.
pub fn list_workers_read(conn: &Connection) -> rusqlite::Result<Vec<Worker>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {WORKER_COLUMNS} FROM workers ORDER BY name"
    ))?;
    stmt.query_map([], Worker::from_read_row)?.collect()
}

/// Decode persisted Python JSON (`NaN`, `Infinity`, `-Infinity` included).
fn decode_py_json(raw: &str) -> Result<Value, String> {
    crate::pycompat::py_json_loads(raw)
        .map(|v| crate::pycompat::to_serde(&v))
        .map_err(|e| format!("{e:?}"))
}

/// A missing legacy column can be displayed as empty. A malformed inventory
/// must never be mistaken for a successful listing.
pub fn decode_list(raw: Option<&str>) -> rusqlite::Result<Vec<Value>> {
    let val = decode_py_json(raw.unwrap_or("[]")).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, e.into())
    })?;
    match val {
        Value::Array(list) => Ok(list),
        _ => Err(rusqlite::Error::FromSqlConversionFailure(
            5,
            rusqlite::types::Type::Text,
            "expected a worker list".into(),
        )),
    }
}

/// `to_serde` turns `NaN` into null and a huge integer into text, and both are valid
/// for a proxied entry's name. 3.x sees a number there, so the report is malformed:
/// keep it malformed, or a service that still runs could count as gone.
fn keep_number_names_malformed(parsed: &PyVal, info: &mut Value) {
    let PyVal::Dict(top) = parsed else { return };
    let Some((_, PyVal::List(entries))) = top.iter().find(|(key, _)| key == "proxied") else {
        return;
    };
    for (index, entry) in entries.iter().enumerate() {
        let PyVal::Dict(fields) = entry else { continue };
        for (key, value) in fields {
            if matches!(key.as_str(), "slug" | "service")
                && matches!(value, PyVal::Int(_) | PyVal::Float(_) | PyVal::TooDeep)
            {
                info["proxied"][index][key.as_str()] = Value::Bool(false);
            }
        }
    }
}

pub fn decode_info(raw: Option<&str>) -> rusqlite::Result<Value> {
    let parsed = crate::pycompat::py_json_loads(raw.unwrap_or("{}")).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            format!("{e:?}").into(),
        )
    })?;
    let mut info = crate::pycompat::to_serde(&parsed);
    keep_number_names_malformed(&parsed, &mut info);
    if !info.is_object() {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            7,
            rusqlite::types::Type::Text,
            "expected a worker info object".into(),
        ));
    }
    Ok(info)
}

/// 3.x read-route fallback for malformed worker container/app JSON.
pub fn decode_list_lossy(raw: Option<&str>) -> Vec<Value> {
    decode_list(raw).unwrap_or_default()
}

/// 3.x read-route fallback for malformed or non-object worker info JSON.
pub fn decode_info_lossy(raw: Option<&str>) -> Value {
    decode_info(raw).unwrap_or_else(|_| serde_json::json!({}))
}

/// Python truthiness of a JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python `str(value)` for the JSON scalars heartbeats carry.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => i.to_string(),
            (None, Some(f)) => crate::pycompat::py_float_repr(f),
            _ => n.to_string(),
        },
        other => other.to_string(),
    }
}

pub fn is_android(info: &Value) -> bool {
    info.get("device_type").and_then(Value::as_str) == Some("android")
        || info
            .get("os")
            .filter(|v| truthy(Some(v)))
            .is_some_and(|v| py_str(v).trim().to_lowercase() == "android")
}

pub fn is_desktop(info: &Value) -> bool {
    info.get("device_type").and_then(Value::as_str) == Some("desktop")
}

pub fn is_blind(info: &Value) -> bool {
    !is_android(info) && !is_desktop(info) && !truthy(info.get("docker_available"))
}

pub fn docker_lost(info: &Value) -> bool {
    !is_android(info)
        && !is_desktop(info)
        && info.get("docker_available") == Some(&Value::Bool(false))
}

pub fn can_see_docker(info: &Value) -> bool {
    !is_android(info) && truthy(info.get("docker_available"))
}

fn opt_str_ok(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null | Value::String(_)))
}

fn proxied_malformed(info: &Value) -> bool {
    let Some(entries) = info.get("proxied") else {
        return false;
    };
    let Some(entries) = entries.as_array() else {
        return true;
    };
    entries
        .iter()
        .any(|e| !e.is_object() || !opt_str_ok(e.get("slug")) || !opt_str_ok(e.get("service")))
}

fn is_false(v: Option<&Value>) -> bool {
    v == Some(&Value::Bool(false))
}

fn is_true(v: Option<&Value>) -> bool {
    v == Some(&Value::Bool(true))
}

pub fn heartbeat_partial(info: &Value) -> bool {
    is_false(info.get("containers_listed"))
        || is_false(info.get("proxied_listed"))
        || proxied_malformed(info)
        || is_false(info.get("routes_read"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inventory {
    NotDocker,
    Blind,
    Partial,
    Complete,
}

pub fn inventory_state(worker: &Worker) -> Inventory {
    let info = &worker.info;
    if is_android(info) || is_desktop(info) {
        return Inventory::NotDocker;
    }
    if is_blind(info) {
        return Inventory::Blind;
    }
    let flag = info.get("containers_listed");
    let complete =
        is_true(flag) || (matches!(flag, None | Some(Value::Null)) && !worker.listed.is_empty());
    if worker.containers.is_none() || !complete || heartbeat_partial(info) {
        return Inventory::Partial;
    }
    Inventory::Complete
}

/// 3.x `fleet_inventory`: `(complete, blind, partial)` over online workers.
pub fn fleet_inventory(workers: &[Worker]) -> (bool, Vec<&Worker>, Vec<&Worker>) {
    let mut docker_online = 0usize;
    let mut blind = Vec::new();
    let mut partial = Vec::new();
    for w in workers.iter().filter(|w| w.online()) {
        match inventory_state(w) {
            Inventory::NotDocker => {}
            Inventory::Blind => blind.push(w),
            Inventory::Partial => {
                docker_online += 1;
                partial.push(w);
            }
            Inventory::Complete => docker_online += 1,
        }
    }
    (
        docker_online > 0 && blind.is_empty() && partial.is_empty(),
        blind,
        partial,
    )
}

/// 3.x `proxies.proxied_entries`.
pub fn proxied_entries(info: &Value) -> Vec<&serde_json::Map<String, Value>> {
    info.get("proxied")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_object)
                .filter(|e| opt_str_ok(e.get("slug")) && opt_str_ok(e.get("service")))
                .collect()
        })
        .unwrap_or_default()
}

/// 3.x `egress.container_slug`.
pub fn container_slug(entry: &serde_json::Map<String, Value>) -> String {
    for key in ["slug", "service"] {
        if let Some(v) = entry.get(key).filter(|v| truthy(Some(v))) {
            return py_str(v);
        }
    }
    String::new()
}

/// 3.x `proxies.routed_entries` (all slugs).
pub fn routed_entries(info: &Value) -> Vec<&serde_json::Map<String, Value>> {
    proxied_entries(info)
        .into_iter()
        .filter(|e| is_true(e.get("routed")))
        .collect()
}

/// One row of 3.x `placement.reported`.
#[derive(Clone, Debug, PartialEq)]
pub struct Reported {
    pub slug: String,
    pub worker_id: i64,
    pub worker: String,
    pub online: bool,
    pub android: bool,
    pub status: String,
}

fn status_text(v: Option<&Value>) -> String {
    match v.filter(|v| truthy(Some(v))) {
        Some(v) => py_str(v),
        None => "unknown".into(),
    }
}

pub fn reported(workers: &[Worker]) -> Vec<Reported> {
    let mut out = Vec::new();
    for w in workers {
        let info = &w.info;
        let online = w.online();
        let row = |slug: String, android: bool, status: String| Reported {
            slug,
            worker_id: w.id,
            worker: w.label(),
            online,
            android,
            status,
        };
        if is_android(info) {
            for app in &w.applications {
                let Some(app) = app.as_object() else { continue };
                let Some(slug) = app.get("slug").filter(|v| truthy(Some(v))) else {
                    continue;
                };
                let status = match app.get("running") {
                    None | Some(Value::Null) => "unknown",
                    Some(v) if truthy(Some(v)) => "running",
                    Some(_) => "stopped",
                };
                out.push(row(py_str(slug), true, status.into()));
            }
            continue;
        }
        for c in &w.listed {
            let Some(c) = c.as_object() else { continue };
            let Some(slug) = c.get("slug").filter(|v| truthy(Some(v))) else {
                continue;
            };
            if c.get("status").and_then(Value::as_str) == Some("missing") {
                continue;
            }
            out.push(row(py_str(slug), false, status_text(c.get("status"))));
        }
        for e in routed_entries(info) {
            if e.get("status").and_then(Value::as_str) == Some("missing") {
                continue;
            }
            let slug = e.get("slug").map_or_else(|| "None".to_owned(), py_str);
            out.push(row(slug, false, status_text(e.get("status"))));
        }
    }
    out
}

/// One worker in 3.x `runs_on[slug]`.
#[derive(Clone, Debug, PartialEq)]
pub struct RunsOn {
    pub worker_id: i64,
    pub name: String,
    pub online: bool,
    pub android: bool,
    pub status: String,
}

/// 3.x `runs_on(workers)[slug]`: one entry per worker, best status, sorted by name.
pub fn runs_on(workers: &[Worker], slug: &str) -> Vec<RunsOn> {
    let mut rows: Vec<RunsOn> = Vec::new();
    for r in reported(workers).into_iter().filter(|r| r.slug == slug) {
        match rows.iter_mut().find(|x| x.worker_id == r.worker_id) {
            Some(cur) if cur.status != "running" && r.status == "running" => {
                *cur = RunsOn {
                    worker_id: r.worker_id,
                    name: r.worker,
                    online: r.online,
                    android: r.android,
                    status: r.status,
                };
            }
            Some(_) => {}
            None => rows.push(RunsOn {
                worker_id: r.worker_id,
                name: r.worker,
                online: r.online,
                android: r.android,
                status: r.status,
            }),
        }
    }
    rows.sort_by_key(|r| r.name.to_lowercase());
    rows
}

/// 3.x `_sqlite_time`: the first 19 characters of SQLite's `datetime('now')`.
pub fn sqlite_time(value: Option<&str>) -> Option<DateTime<Utc>> {
    let v = value?;
    let head = v.get(..19)?;
    NaiveDateTime::parse_from_str(&head.replace(' ', "T"), "%Y-%m-%dT%H:%M:%S")
        .ok()
        .map(|n| n.and_utc())
}

/// 3.x `routed_moves`.
pub fn routed_moves(worker: &Worker, cutoff: Option<DateTime<Utc>>) -> Vec<String> {
    if let Some(cutoff) = cutoff {
        let seen = sqlite_time(worker.last_heartbeat.as_deref());
        if !worker.online() || seen.is_none_or(|s| s < cutoff) {
            return Vec::new();
        }
    }
    let info = &worker.info;
    let Some(copies) = info.get("proxied").and_then(Value::as_array) else {
        return Vec::new();
    };
    copies
        .iter()
        .filter_map(Value::as_object)
        .filter(|e| truthy(e.get("slug")) && is_true(e.get("routed_move")))
        .map(|e| py_str(&e["slug"]))
        .collect()
}

/// 3.x `inventory_time`.
pub fn inventory_time(worker: &Worker, cutoff: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    let info = &worker.info;
    if worker.containers.is_none()
        || (cutoff.is_some() && !worker.online())
        || !is_true(info.get("docker_available"))
        || !is_true(info.get("containers_listed"))
        || !info.get("proxied").is_some_and(Value::is_array)
        || !is_true(info.get("proxied_listed"))
        || !is_true(info.get("routes_read"))
    {
        return None;
    }
    let seen = sqlite_time(worker.last_heartbeat.as_deref())?;
    (cutoff.is_none_or(|c| seen >= c)).then_some(seen)
}

/// One row of 3.x `main._parse_worker_containers` (online workers only), with
/// the fields the server routes read.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerContainer {
    pub slug: String,
    pub worker_id: i64,
    /// `c.get("status", "unknown")` as reported.
    pub status: Value,
    /// `c.get("cpu_percent", 0)` for a container (absent is 0, null stays null);
    /// the routed entry's own value (absent is null); 0 for an Android app.
    pub cpu_percent: Value,
    pub routed: bool,
    pub android: bool,
}

fn nonblank_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

/// 3.x `main._parse_worker_containers(workers)` (online_only).
pub fn worker_containers(workers: &[Worker]) -> Vec<WorkerContainer> {
    let mut out = Vec::new();
    for w in workers.iter().filter(|w| w.online()) {
        let info = &w.info;
        if !is_android(info) {
            for c in w.listed.iter().filter_map(Value::as_object) {
                let Some(slug) = nonblank_str(c.get("slug")) else {
                    continue;
                };
                out.push(WorkerContainer {
                    slug: slug.to_owned(),
                    worker_id: w.id,
                    status: c.get("status").cloned().unwrap_or_else(|| "unknown".into()),
                    cpu_percent: c.get("cpu_percent").cloned().unwrap_or_else(|| 0.into()),
                    routed: false,
                    android: false,
                });
            }
            for e in routed_entries(info) {
                let Some(slug) = nonblank_str(e.get("slug")) else {
                    continue;
                };
                out.push(WorkerContainer {
                    slug: slug.to_owned(),
                    worker_id: w.id,
                    status: status_text(e.get("status")).into(),
                    cpu_percent: e.get("cpu_percent").cloned().unwrap_or(Value::Null),
                    routed: true,
                    android: false,
                });
            }
        } else {
            for a in w.applications.iter().filter_map(Value::as_object) {
                let Some(slug) = nonblank_str(a.get("slug")) else {
                    continue;
                };
                let status = match a.get("running") {
                    None | Some(Value::Null) => "unknown",
                    Some(v) if truthy(Some(v)) => "running",
                    Some(_) => "stopped",
                };
                out.push(WorkerContainer {
                    slug: slug.to_owned(),
                    worker_id: w.id,
                    status: status.into(),
                    cpu_percent: 0.into(),
                    routed: false,
                    android: true,
                });
            }
        }
    }
    out
}
