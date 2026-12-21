//! Where each service runs, from the workers' last heartbeats: a port of the
//! parts of 3.x `app/placement.py` (and `app/proxies.py` routed entries) the
//! server routes need.

use chrono::{DateTime, NaiveDateTime, Utc};
use rusqlite::Connection;
use serde_json::Value;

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
}

pub const WORKER_COLUMNS: &str =
    "id, name, client_id, status, last_heartbeat, containers, apps, system_info";

impl Worker {
    pub fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            client_id: row.get(2)?,
            status: row.get(3)?,
            last_heartbeat: row.get(4)?,
            containers: row.get(5)?,
            apps: row.get(6)?,
            system_info: row.get(7)?,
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

    pub fn info(&self) -> Value {
        json_or(
            self.system_info.as_deref(),
            Value::Object(Default::default()),
        )
    }

    pub fn containers(&self) -> Vec<Value> {
        list_of(self.containers.as_deref())
    }

    pub fn apps(&self) -> Vec<Value> {
        list_of(self.apps.as_deref())
    }
}

/// 3.x `list_workers`: every row, `ORDER BY name`.
pub fn list_workers(conn: &Connection) -> rusqlite::Result<Vec<Worker>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {WORKER_COLUMNS} FROM workers ORDER BY name"
    ))?;
    stmt.query_map([], Worker::from_row)?.collect()
}

/// 3.x `placement._json`: parse, else the fallback; a wrong type is the fallback.
fn json_or(raw: Option<&str>, fallback: Value) -> Value {
    match serde_json::from_str::<Value>(raw.unwrap_or("")) {
        Ok(v) if std::mem::discriminant(&v) == std::mem::discriminant(&fallback) => v,
        _ => fallback,
    }
}

fn list_of(raw: Option<&str>) -> Vec<Value> {
    match json_or(raw, Value::Array(Vec::new())) {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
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
    let info = worker.info();
    if is_android(&info) || is_desktop(&info) {
        return Inventory::NotDocker;
    }
    if is_blind(&info) {
        return Inventory::Blind;
    }
    let flag = info.get("containers_listed");
    let complete = is_true(flag)
        || (matches!(flag, None | Some(Value::Null)) && !worker.containers().is_empty());
    if !complete || heartbeat_partial(&info) {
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
        let info = w.info();
        let online = w.online();
        let row = |slug: String, android: bool, status: String| Reported {
            slug,
            worker_id: w.id,
            worker: w.label(),
            online,
            android,
            status,
        };
        if is_android(&info) {
            for app in w.apps() {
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
        for c in w.containers() {
            let Some(c) = c.as_object() else { continue };
            let Some(slug) = c.get("slug").filter(|v| truthy(Some(v))) else {
                continue;
            };
            if c.get("status").and_then(Value::as_str) == Some("missing") {
                continue;
            }
            out.push(row(py_str(slug), false, status_text(c.get("status"))));
        }
        for e in routed_entries(&info) {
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
    let info = worker.info();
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
    let info = worker.info();
    if (cutoff.is_some() && !worker.online())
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

/// 3.x `_safe_json`: parsed JSON, or the fallback on bad text or NULL.
fn safe_json(raw: Option<&str>, fallback: Value) -> Value {
    raw.and_then(|r| serde_json::from_str(r).ok())
        .unwrap_or(fallback)
}

fn nonblank_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.trim().is_empty())
}

/// 3.x `main._parse_worker_containers(workers)` (online_only).
pub fn worker_containers(workers: &[Worker]) -> Vec<WorkerContainer> {
    let mut out = Vec::new();
    for w in workers.iter().filter(|w| w.online()) {
        let info = match safe_json(w.system_info.as_deref(), json_obj()) {
            v @ Value::Object(_) => v,
            _ => json_obj(),
        };
        let android = is_android(&info);
        if !android {
            if let Value::Array(items) =
                safe_json(w.containers.as_deref(), Value::Array(Vec::new()))
            {
                for c in items.iter().filter_map(Value::as_object) {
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
            }
            for e in routed_entries(&info) {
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
        } else if let Value::Array(apps) = safe_json(w.apps.as_deref(), Value::Array(Vec::new())) {
            for a in apps.iter().filter_map(Value::as_object) {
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

fn json_obj() -> Value {
    Value::Object(serde_json::Map::new())
}
