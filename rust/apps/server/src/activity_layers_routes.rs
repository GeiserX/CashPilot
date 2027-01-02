//! Live `ServerStore`-backed activity container, security layers, runtime choice,
//! and Secure VM commands routes.
//!
//! - `GET /api/activity/container` (`app/routers/activity.py:109`)
//! - `GET /api/layers` (`app/routers/layers.py:34`)
//! - `POST /api/workers/{worker_id}/runtime-choice` (`app/routers/layers.py:59`)
//! - `GET /api/workers/{worker_id}/secure-vm/commands` (`app/routers/secure_vm.py:88`)
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, OnceLock},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_server_auth::GuardDeferred;
use cashpilot_store_server::{ServerStore, WorkerRow};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

use crate::{
    custom_services_routes::{is_custom_slug, load_custom_service},
    live_routes,
    s6a_support::{
        Tr, check_field, detail, internal_error, is_android, is_desktop, issue, list_workers,
        parse_json_list, parse_query_int, py_display, py_str, query_last, sql_value, system_info,
        take_chars, truthy, validation,
    },
};

const RAW_HOURS: i64 = 24;
const RAW_SECONDS: i64 = 86_400;
const CHOICES: &[&str] = &["runc", "gvisor"];
const VM_FENCE_STALE: f64 = 600.0;

/// `layers_ui._lock()`: a choice change reads the worker's record and writes it back.
/// Held across each read and write of a worker's runtime choices.
pub(crate) static CHOICE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone)]
struct ActivityLayersState {
    store: Arc<ServerStore>,
    fixed_now: Option<DateTime<Utc>>,
}

fn now_utc(fixed_now: Option<DateTime<Utc>>) -> DateTime<Utc> {
    fixed_now.unwrap_or_else(Utc::now)
}

fn features(info: &Value) -> BTreeSet<String> {
    info.get("features")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(py_display).collect())
        .unwrap_or_default()
}

fn int_error(loc: Value, raw: &str) -> Value {
    issue(
        loc,
        "int_parsing",
        "Input should be a valid integer, unable to parse string as an integer",
        Some(json!(raw)),
    )
}

/// An `int` query field with its default, collecting the 422 entry.
fn query_int_or(query: Option<&str>, name: &str, default: i64, errors: &mut Vec<Value>) -> i64 {
    match query_last(query, name) {
        None => default,
        Some(raw) => parse_query_int(&raw).unwrap_or_else(|| {
            errors.push(int_error(json!(["query", name]), &raw));
            default
        }),
    }
}

/// `activity._workers()`: every worker but phones, in `list_workers()` order.
fn activity_workers(store: &ServerStore) -> Result<Vec<WorkerRow>, rusqlite::Error> {
    Ok(list_workers(store)?
        .into_iter()
        .filter(|w| !is_android(&system_info(w)))
        .collect())
}

/// `database.get_activity_series` as `activity_ui.series` points, per (worker, container).
fn series_rows(
    conn: &Connection,
    since: i64,
    hourly: bool,
    filter: Option<(i64, &str)>,
) -> rusqlite::Result<Vec<(i64, String, Value)>> {
    let (wid, container) = filter.map_or((None, None), |(w, c)| (Some(w), Some(c)));
    let sql = if hourly {
        "SELECT worker_id, container, (window_end - 1) / 3600 * 3600 AS t, SUM(opens), \
         SUM(attempt_fails), MAX(est_max) FROM activity_samples \
         WHERE window_end >= ?1 AND (?2 IS NULL OR worker_id = ?2) AND (?3 IS NULL OR container = ?3) \
         GROUP BY worker_id, container, t ORDER BY worker_id, container, t"
    } else {
        "SELECT worker_id, container, window_end AS t, opens, attempt_fails, est_max \
         FROM activity_samples \
         WHERE window_end >= ?1 AND (?2 IS NULL OR worker_id = ?2) AND (?3 IS NULL OR container = ?3) \
         ORDER BY worker_id, container, t"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![since, wid, container], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            json!([
                sql_value(r, 2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ]),
        ))
    })?;
    rows.collect()
}

type DimRow = (i64, String, String, String, i64);

/// `database.get_activity_dims`.
fn dim_rows(
    conn: &Connection,
    since_hour: i64,
    filter: Option<(i64, &str)>,
) -> rusqlite::Result<Vec<DimRow>> {
    let (wid, container) = filter.map_or((None, None), |(w, c)| (Some(w), Some(c)));
    let mut stmt = conn.prepare(
        "SELECT worker_id, container, dim, value, SUM(sightings) FROM activity_hourly \
         WHERE hour >= ?1 AND (?2 IS NULL OR worker_id = ?2) AND (?3 IS NULL OR container = ?3) \
         GROUP BY worker_id, container, dim, value",
    )?;
    let rows = stmt.query_map(params![since_hour, wid, container], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })?;
    rows.collect()
}

/// `activity_ui.dims(rows, top)`.
fn dims(rows: &[&DimRow], top: usize) -> Map<String, Value> {
    let mut totals: Vec<(String, BTreeMap<String, i64>)> = Vec::new();
    for (_, _, dim, value, n) in rows {
        let idx = match totals.iter().position(|(d, _)| d == dim) {
            Some(i) => i,
            None => {
                totals.push((dim.clone(), BTreeMap::new()));
                totals.len() - 1
            }
        };
        *totals[idx].1.entry(value.clone()).or_insert(0) += n;
    }
    totals
        .into_iter()
        .map(|(dim, values)| {
            let mut items: Vec<(String, i64)> = values.into_iter().collect();
            items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let top: Vec<Value> = items
                .into_iter()
                .take(top)
                .map(|(v, n)| json!([v, n]))
                .collect();
            (dim, Value::Array(top))
        })
        .collect()
}

/// Port of `app/routers/activity.py:api_activity_container`.
async fn get_activity_container(
    State(state): State<ActivityLayersState>,
    deferred: Option<Extension<GuardDeferred>>,
    RawQuery(query): RawQuery,
    tr: Tr,
) -> Response {
    let q = query.as_deref();
    let mut errors = Vec::new();
    let worker_id = query_int_or(q, "worker_id", 0, &mut errors);
    let container = query_last(q, "container").unwrap_or_default();
    let days = query_int_or(q, "days", 1, &mut errors);
    if !errors.is_empty() {
        return validation(errors);
    }
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    if container.is_empty() {
        return detail(StatusCode::BAD_REQUEST, tr.s("api.container_required"));
    }
    if !matches!(days, 1 | 7 | 30) {
        return detail(StatusCode::BAD_REQUEST, tr.s("api.days_must_1_7_30"));
    }
    let Ok(workers) = activity_workers(&state.store) else {
        return internal_error();
    };
    let Some(w) = workers.into_iter().find(|w| w.id == worker_id) else {
        return detail(StatusCode::NOT_FOUND, tr.s("api.worker_not_found"));
    };
    let now = now_utc(state.fixed_now).timestamp();
    let since = now - days * 86400;
    let result = state.store.with_connection(|conn| {
        let series = series_rows(conn, since, days > 1, Some((worker_id, container.as_str())))?;
        let dim_list = dim_rows(
            conn,
            since - since % 3600,
            Some((worker_id, container.as_str())),
        )?;
        let mut stmt = conn.prepare(
            "SELECT window_end, dir, proto, ip, port, class, asn, cc, seen FROM activity_dest_raw \
             WHERE worker_id = ?1 AND container = ?2 AND window_end >= ?3 \
             ORDER BY window_end DESC, seen DESC LIMIT 2000",
        )?;
        let raw = stmt
            .query_map(params![worker_id, container, now - RAW_SECONDS], |r| {
                let mut m = Map::new();
                for (i, k) in [
                    "window_end",
                    "dir",
                    "proto",
                    "ip",
                    "port",
                    "class",
                    "asn",
                    "cc",
                    "seen",
                ]
                .iter()
                .enumerate()
                {
                    m.insert((*k).to_owned(), sql_value(r, i)?);
                }
                Ok(Value::Object(m))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>((series, dim_list, raw))
    });
    let Ok((series, dim_list, raw)) = result else {
        return internal_error();
    };
    let all: Vec<&DimRow> = dim_list.iter().collect();
    Json(json!({
        "worker_id": worker_id,
        "name": w.name,
        "container": container,
        "days": days,
        "series": series.into_iter().map(|(_, _, p)| p).collect::<Vec<_>>(),
        "dims": dims(&all, 50),
        "raw": raw,
        "raw_hours": RAW_HOURS,
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// app/layers_ui.py
// ---------------------------------------------------------------------------

fn choice_key(w: &WorkerRow) -> String {
    let id = if w.client_id.is_empty() {
        w.id.to_string()
    } else {
        w.client_id.clone()
    };
    format!("worker_{id}_runtime_choice")
}

#[derive(Default, Clone)]
struct Stored {
    default: Option<String>,
    earners: BTreeMap<String, Option<String>>,
}

/// `layers_ui.choices(worker)`.
fn load_choices(store: &ServerStore, w: &WorkerRow) -> Result<Stored, ()> {
    let raw = store
        .get_config(&choice_key(w))
        .map_err(|_| ())?
        .unwrap_or_default();
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&raw) else {
        return Ok(Stored::default());
    };
    let pick = |v: &Value| {
        v.as_str()
            .filter(|s| CHOICES.contains(s))
            .map(str::to_owned)
    };
    let default = data.get("default").and_then(pick);
    let mut earners = BTreeMap::new();
    if let Some(Value::Object(map)) = data.get("earners") {
        for (k, v) in map {
            if v.is_null() {
                earners.insert(k.clone(), None);
            } else if let Some(c) = pick(v) {
                earners.insert(k.clone(), Some(c));
            }
        }
    }
    Ok(Stored { default, earners })
}

fn save_choices(store: &ServerStore, w: &WorkerRow, s: &Stored) -> Result<(), ()> {
    let earners: Map<String, Value> = s
        .earners
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let payload = json!({ "default": s.default, "earners": earners }).to_string();
    store.set_config(&choice_key(w), &payload).map_err(|_| ())
}

fn report(info: &Value) -> Option<&Value> {
    info.get("layers").filter(|v| v.is_object())
}

fn runtime_facts(report: Option<&Value>) -> Vec<&Value> {
    report
        .and_then(|r| r.get("runtimes"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|f| f.is_object()).collect())
        .unwrap_or_default()
}

/// `layers_ui.kind(runtime, report)`.
fn runtime_kind(runtime: Option<&Value>, report: Option<&Value>) -> Option<&'static str> {
    let rt = runtime.and_then(Value::as_str).filter(|r| !r.is_empty())?;
    for fact in runtime_facts(report) {
        if fact.get("name").and_then(Value::as_str) == Some(rt) {
            return Some(if truthy(fact.get("gvisor")) {
                "gvisor"
            } else {
                "runc"
            });
        }
    }
    Some(if rt.starts_with("runsc") {
        "gvisor"
    } else {
        "runc"
    })
}

/// `layers_ui.gvisor_ready(report, net_raw)`.
fn gvisor_ready(report: Option<&Value>, net_raw: bool) -> bool {
    let allowed = report
        .and_then(|r| r.get("proxy_runtimes"))
        .and_then(Value::as_array);
    runtime_facts(report).into_iter().any(|f| {
        truthy(f.get("gvisor"))
            && truthy(f.get("hostnet"))
            && (truthy(f.get("net_raw")) || !net_raw)
            && allowed.is_none_or(|a| a.contains(f.get("name").unwrap_or(&Value::Null)))
    })
}

/// `layers_ui.gvisor_state(info)`.
fn gvisor_state(tr: Tr, info: &Value) -> (&'static str, String) {
    let rep = report(info);
    let os = py_str(info.get("os")).to_lowercase();
    if os.contains("unraid") {
        return ("unsupported", tr.s("layers.why.unraid"));
    }
    if !os.is_empty() && !os.starts_with("linux") {
        return ("unsupported", tr.s("layers.why.not_linux"));
    }
    if rep.is_none() || !features(info).contains("runtime_choice") {
        return ("unknown", tr.s("layers.why.old_worker"));
    }
    if rep
        .and_then(|r| r.get("runtimes"))
        .is_none_or(Value::is_null)
    {
        return ("unknown", tr.s("layers.why.no_docker"));
    }
    if gvisor_ready(rep, false) {
        return ("installed", String::new());
    }
    ("missing", tr.s("layers.why.missing"))
}

fn catalog_service(slug: &str) -> Option<Value> {
    live_routes::load_catalog()
        .get(slug)
        .map(|s| s.data().clone())
}

fn service_name(slug: &str) -> String {
    match catalog_service(slug).map(|s| py_str(s.get("name"))) {
        Some(n) if !n.is_empty() => n,
        _ => slug.to_owned(),
    }
}

/// `layers_ui.overruled(slug, info, choice)` with the catalog's network mode.
fn overruled(tr: Tr, slug: &str, info: &Value, choice: &str) -> Option<String> {
    let svc = catalog_service(slug).unwrap_or(Value::Null);
    let docker = svc.get("docker").cloned().unwrap_or(Value::Null);
    let required = docker
        .get("runtime")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty());
    if let Some(required) = required {
        let kind = if required.starts_with("runsc") {
            "gvisor"
        } else {
            "runc"
        };
        if kind != choice {
            let name = service_name(slug);
            let reason = docker
                .get("runtime_reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|r| !r.is_empty());
            return Some(match reason {
                Some(reason) => tr.t(
                    "layers.why.catalog_reason",
                    json!({ "service": name, "runtime": required, "reason": reason }),
                ),
                None => tr.t(
                    "layers.why.catalog",
                    json!({ "service": name, "runtime": required }),
                ),
            });
        }
    }
    // `_pin`: the worker applies both variables to bridge networking only.
    let network_mode = match docker.get("network_mode") {
        Some(v) if truthy(Some(v)) => py_display(v),
        _ => "bridge".to_owned(),
    };
    if network_mode != "bridge" && network_mode != "default" {
        return None;
    }
    let pins = report(info)
        .and_then(|r| r.get("pins"))
        .filter(|p| p.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(Value::Object(overrides)) = pins.get("overrides")
        && let Some(rt) = overrides.get(slug)
    {
        return Some(tr.t(
            "layers.why.pin_override",
            json!({ "slug": slug, "runtime": py_display(rt) }),
        ));
    }
    if let Some(d) = pins.get("default").filter(|d| truthy(Some(d))) {
        return Some(tr.t(
            "layers.why.pin_default",
            json!({ "runtime": py_display(d) }),
        ));
    }
    None
}

/// `layers_ui.locked(slug, info, choice)`.
fn locked(tr: Tr, slug: &str, info: &Value, choice: &str) -> Option<String> {
    if let Some(why) = overruled(tr, slug, info, choice) {
        return Some(why);
    }
    let (state, why) = gvisor_state(tr, info);
    if state == "unknown" || state == "unsupported" {
        return Some(why);
    }
    if choice == "gvisor" && state != "installed" {
        return Some(tr.s("layers.why.install_first"));
    }
    let needs_net_raw = catalog_service(slug)
        .and_then(|s| s.get("docker").and_then(|d| d.get("cap_add")).cloned())
        .and_then(|c| c.as_array().cloned())
        .is_some_and(|caps| {
            caps.iter().any(|c| {
                let up = py_display(c).to_uppercase();
                up.strip_prefix("CAP_").unwrap_or(&up) == "NET_RAW"
            })
        });
    if choice == "gvisor" && !slug.is_empty() && needs_net_raw && !gvisor_ready(report(info), true)
    {
        return Some(tr.t(
            "layers.why.net_raw_missing",
            json!({ "service": service_name(slug) }),
        ));
    }
    None
}

/// `layers_ui.fence(container, info)`.
fn fence(c: &Value, info: &Value) -> Value {
    let Some(network) = c.get("network").filter(|n| !n.is_null()) else {
        return Value::Null;
    };
    let iso = info
        .get("isolation")
        .filter(|i| i.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let Some(mode) = iso.get("mode").filter(|m| !m.is_null()) else {
        return Value::Null;
    };
    if network == "cashpilot-isolated" {
        if mode != "on" {
            return json!(false);
        }
        let state = iso
            .get("fence")
            .filter(|f| f.is_object())
            .and_then(|f| f.get("state"))
            .filter(|s| !s.is_null());
        return match state {
            None => Value::Null,
            Some(s) if s == "applied" => json!(true),
            Some(s) if s == "n/a" => Value::Null,
            Some(_) => json!(false),
        };
    }
    json!(mode == "operator" && Some(network) == iso.get("network"))
}

fn is_secure_vm(info: &Value) -> bool {
    features(info).contains("secure_vm") && info.get("secure_vm").is_some_and(Value::is_object)
}

/// `layers_ui.secure_vm(info)`.
fn secure_vm(info: &Value, now: f64) -> Value {
    if !is_secure_vm(info) {
        return Value::Null;
    }
    let block = &info["secure_vm"];
    let mut view = json!({ "host": py_str(block.get("host")), "state": "unknown", "reason": "" });
    let Some(f) = block.get("fence").filter(|f| f.is_object()) else {
        return view;
    };
    view["reason"] = json!(take_chars(&py_str(f.get("reason")), 200));
    let state = f.get("state").and_then(Value::as_str);
    if state == Some("failed") {
        view["state"] = json!("failed");
    } else if state == Some("ok")
        && let Some(checked) = f.get("checked_at").and_then(Value::as_f64)
    {
        let age = now - checked;
        if age >= 0.0 {
            view["state"] = json!(if age <= VM_FENCE_STALE { "ok" } else { "stale" });
        }
    }
    view
}

/// `layers_ui.worker_view(worker, stored)`.
fn worker_view(tr: Tr, w: &WorkerRow, stored: &Stored, now: f64) -> Value {
    let info = system_info(w);
    let rep = report(&info);
    let vm = secure_vm(&info, now);
    let mut earners = Vec::new();
    let mut seen = BTreeSet::new();
    for c in parse_json_list(&w.containers_json)
        .into_iter()
        .filter(Value::is_object)
    {
        let slug = py_str(c.get("slug"));
        if slug.is_empty()
            || seen.contains(&slug)
            || c.get("deployed_by").and_then(Value::as_str) == Some("external")
        {
            continue;
        }
        seen.insert(slug.clone());
        let runtime = runtime_kind(c.get("runtime"), rep);
        let choice = stored.earners.get(&slug).cloned().flatten();
        let current = choice.as_deref().or(runtime).unwrap_or("runc");
        let other = if current == "runc" { "gvisor" } else { "runc" };
        let vm_flag = if vm.is_null() {
            Value::Null
        } else {
            match vm["state"].as_str() {
                Some("ok") => json!(true),
                Some("failed") => json!(false),
                _ => Value::Null,
            }
        };
        earners.push(json!({
            "slug": slug,
            "service": service_name(&slug),
            "status": c.get("status").cloned().unwrap_or(Value::Null),
            "runtime": runtime,
            "runtime_name": c.get("runtime").cloned().unwrap_or(Value::Null),
            "fence": fence(&c, &info),
            "vm": vm_flag,
            "choice": choice,
            "locked": locked(tr, &slug, &info, other),
        }));
    }
    let (state, why) = gvisor_state(tr, &info);
    let default_locks: Map<String, Value> = CHOICES
        .iter()
        .map(|c| {
            let v = if stored.default.as_deref() == Some(*c) {
                None
            } else {
                locked(tr, "", &info, c)
            };
            ((*c).to_owned(), json!(v))
        })
        .collect();
    let from_report = |k: &str| rep.and_then(|r| r.get(k)).cloned().unwrap_or(Value::Null);
    json!({
        "known": rep.is_some(),
        "gvisor": { "state": state, "why": why },
        "check": from_report("gvisor_check"),
        "can_check": features(&info).contains("gvisor_check"),
        "kvm": from_report("kvm"),
        "secure_vm": vm,
        "pins": from_report("pins"),
        "default": stored.default,
        "default_locks": default_locks,
        "earners": earners,
    })
}

/// `layers.py:_workers()`: no phones, no Desktop.
fn layer_workers(store: &ServerStore) -> Result<Vec<WorkerRow>, rusqlite::Error> {
    Ok(list_workers(store)?
        .into_iter()
        .filter(|w| {
            let info = system_info(w);
            !is_android(&info) && !is_desktop(&info)
        })
        .collect())
}

/// The server only prints instructions. It never runs a helper on the host.
/// Keep the filenames, actions and argument order in step with app/layer_scripts.py,
/// app/layers_ui.py and app/routers/secure_vm.py.
enum Layer<'a> {
    Gvisor,
    InstallVm { ui: &'a str, host: &'a str },
    ManageVm,
}

impl Layer<'_> {
    fn image_commands(&self, tr: Tr) -> Value {
        static GVISOR: OnceLock<String> = OnceLock::new();
        static VM: OnceLock<String> = OnceLock::new();
        let cache = match self {
            Self::Gvisor => &GVISOR,
            Self::InstallVm { .. } | Self::ManageVm => &VM,
        };
        self.commands(
            tr,
            &crate::store_bridge::release().current,
            std::path::Path::new("/app/scripts"),
            cache,
        )
    }

    fn commands(
        &self,
        tr: Tr,
        version: &str,
        scripts: &std::path::Path,
        cache: &OnceLock<String>,
    ) -> Value {
        use crate::action_routes::shlex_quote;
        use sha2::{Digest, Sha256};

        let release = version.strip_prefix('v').unwrap_or(version);
        if release.split('.').count() != 3
            || release
                .split('.')
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
        {
            return json!({ "error": tr.s("layers.cmd.dev_build") });
        }
        let name = match self {
            Self::Gvisor => "cashpilot-gvisor",
            Self::InstallVm { .. } | Self::ManageVm => "cashpilot-vm",
        };
        // Cache successful reads of the image's own copy, never the download.
        let digest = if let Some(digest) = cache.get() {
            digest
        } else {
            let Ok(bytes) = std::fs::read(scripts.join(name)) else {
                return json!({ "error": tr.t("layers.cmd.not_shipped", json!({ "name": name })) });
            };
            cache.get_or_init(|| hex::encode(Sha256::digest(bytes)))
        };
        let tag = format!("v{release}");
        let url =
            format!("https://raw.githubusercontent.com/GeiserX/CashPilot/{tag}/scripts/{name}");
        let command = |args: &[&str]| {
            let run = args
                .iter()
                .map(|arg| shlex_quote(arg))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                r#"d=$(mktemp -d) && curl -fsSL -o "$d/{name}" {url} && echo "{digest}  $d/{name}" | sha256sum -c - && sudo bash "$d/{name}" {run}"#
            )
        };
        match self {
            Self::Gvisor => json!({
                "install": command(&["install"]),
                "status": command(&["status"]),
                "undo": command(&["undo"]),
            }),
            Self::InstallVm { ui, host } => json!({
                "install": command(&["install", "--ui", ui, "--host-worker", host, "--ref", &tag]),
            }),
            Self::ManageVm => json!({
                "status": command(&["status"]),
                "verify": command(&["verify"]),
                "remove": command(&["remove"]),
            }),
        }
    }
}

/// Port of `app/routers/layers.py:api_layers`.
async fn get_layers(State(state): State<ActivityLayersState>, tr: Tr) -> Response {
    let now = now_utc(state.fixed_now).timestamp() as f64;
    let Ok(workers) = layer_workers(&state.store) else {
        return internal_error();
    };
    let mut views = Map::new();
    for w in workers {
        let Ok(stored) = load_choices(&state.store, &w) else {
            return internal_error();
        };
        views.insert(w.id.to_string(), worker_view(tr, &w, &stored, now));
    }
    Json(json!({ "workers": views, "commands": Layer::Gvisor.image_commands(tr) })).into_response()
}

/// Port of `app/routers/layers.py:api_runtime_choice`.
async fn post_runtime_choice(
    State(state): State<ActivityLayersState>,
    deferred: Option<Extension<GuardDeferred>>,
    Path(raw_id): Path<String>,
    tr: Tr,
    headers: axum::http::HeaderMap,
    bytes: Bytes,
) -> Response {
    // FastAPI validates the path and the body together; under /api/workers/
    // a 422 keeps no `input`.
    let mut errors = Vec::new();
    let worker_id = parse_query_int(&raw_id);
    if worker_id.is_none() {
        errors.push(issue(
            json!(["path", "worker_id"]),
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
            None,
        ));
    }
    let body = match crate::s6a_support::model_body_into(&headers, &bytes, false, &mut errors) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    if let Some(ref body) = body {
        check_field(body, "slug", "str?", false, None, &mut errors);
        if !body.contains_key("choice") {
            errors.push(crate::s6a_support::missing(json!(["body", "choice"]), None));
        } else {
            check_field(body, "choice", "str?", false, None, &mut errors);
        }
    }
    if !errors.is_empty() {
        return validation(errors);
    }
    let body = body.unwrap_or_default();
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let Some(worker_id) = worker_id else {
        return internal_error();
    };
    let slug = body.get("slug").and_then(Value::as_str).map(str::to_owned);
    let choice = body
        .get("choice")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(c) = &choice
        && !CHOICES.contains(&c.as_str())
    {
        return detail(
            StatusCode::BAD_REQUEST,
            "choice takes one of runc, gvisor, or null",
        );
    }
    let Ok(workers) = layer_workers(&state.store) else {
        return internal_error();
    };
    let Some(w) = workers.into_iter().find(|w| w.id == worker_id) else {
        return detail(StatusCode::NOT_FOUND, "Worker not found");
    };
    let info = system_info(&w);
    if let Some(slug) = &slug {
        let known = if catalog_service(slug).is_some() {
            true
        } else if is_custom_slug(slug) {
            match load_custom_service(&state.store, slug) {
                Ok(found) => found.is_some(),
                Err(resp) => return resp,
            }
        } else {
            false
        };
        if !known {
            return detail(StatusCode::NOT_FOUND, format!("Service '{slug}' not found"));
        }
    }
    if let Some(c) = &choice
        && let Some(why) = locked(tr, slug.as_deref().unwrap_or(""), &info, c)
    {
        return detail(StatusCode::CONFLICT, why);
    }
    let stored = {
        let _guard = CHOICE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(mut stored) = load_choices(&state.store, &w) else {
            return internal_error();
        };
        match &slug {
            Some(slug) => {
                stored.earners.insert(slug.clone(), choice.clone());
            }
            None => {
                let rep = report(&info);
                for c in parse_json_list(&w.containers_json)
                    .into_iter()
                    .filter(Value::is_object)
                {
                    if c.get("deployed_by").and_then(Value::as_str) == Some("external") {
                        continue;
                    }
                    let s = py_str(c.get("slug"));
                    if !s.is_empty() && !stored.earners.contains_key(&s) {
                        let kind = runtime_kind(c.get("runtime"), rep).map(str::to_owned);
                        stored.earners.insert(s, kind);
                    }
                }
                stored.default = choice.clone();
            }
        }
        if save_choices(&state.store, &w, &stored).is_err() {
            return internal_error();
        }
        stored
    };
    let now = now_utc(state.fixed_now).timestamp() as f64;
    Json(worker_view(tr, &w, &stored, now)).into_response()
}

// ---------------------------------------------------------------------------
// app/routers/secure_vm.py
// ---------------------------------------------------------------------------

/// `secure_vm._ui_url(raw)`: `scheme://netloc`, or the 400.
fn ui_url(tr: Tr, raw: &str) -> Result<(String, String), Response> {
    let bad = || detail(StatusCode::BAD_REQUEST, tr.s("secure_vm.cmd.bad_ui_url"));
    let trimmed = crate::s6a_support::py_strip(raw);
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(bad());
    };
    let scheme = scheme.to_lowercase();
    let netloc = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !matches!(scheme.as_str(), "http" | "https")
        || netloc.contains('@')
        || netloc.ends_with(':')
        || raw.chars().count() > 300
        || raw.chars().any(crate::s6a_support::py_space)
    {
        return Err(bad());
    }
    // `urlsplit(...).hostname` and `.port`.
    let (host, port) = if let Some(inner) = netloc.strip_prefix('[') {
        let Some((h, tail)) = inner.split_once(']') else {
            return Err(bad());
        };
        (h.to_lowercase(), tail.strip_prefix(':'))
    } else {
        match netloc.rsplit_once(':') {
            Some((h, p)) => (h.to_lowercase(), Some(p)),
            None => (netloc.to_lowercase(), None),
        }
    };
    if host.is_empty() {
        return Err(bad());
    }
    if let Some(p) = port {
        match p.parse::<u32>() {
            Ok(n) if (1..=65535).contains(&n) => {}
            _ => return Err(bad()),
        }
    }
    Ok((format!("{scheme}://{netloc}"), host))
}

/// Port of `app/routers/secure_vm.py:api_secure_vm_commands`.
async fn get_secure_vm_commands(
    State(state): State<ActivityLayersState>,
    deferred: Option<Extension<GuardDeferred>>,
    Path(raw_id): Path<String>,
    RawQuery(query): RawQuery,
    tr: Tr,
) -> Response {
    let Some(worker_id) = parse_query_int(&raw_id) else {
        return validation(vec![issue(
            json!(["path", "worker_id"]),
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
            None,
        )]);
    };
    if deferred.is_some() {
        return StatusCode::OK.into_response();
    }
    let raw_url = query_last(query.as_deref(), "ui_url").unwrap_or_default();
    let Ok(workers) = list_workers(&state.store) else {
        return internal_error();
    };
    let Some(host) = workers.iter().find(|w| w.id == worker_id) else {
        return detail(StatusCode::NOT_FOUND, "Worker not found");
    };
    let info = system_info(host);
    if is_android(&info) || is_desktop(&info) || is_secure_vm(&info) {
        return detail(StatusCode::BAD_REQUEST, tr.s("secure_vm.cmd.not_a_host"));
    }
    let hosts_named = |name: &str| -> Vec<&WorkerRow> {
        workers
            .iter()
            .filter(|w| w.name == name && !is_secure_vm(&system_info(w)))
            .collect()
    };
    if hosts_named(&host.name).len() > 1 {
        return detail(
            StatusCode::CONFLICT,
            tr.t("secure_vm.cmd.same_name", json!({ "name": host.name })),
        );
    }
    // `vm_host`: the one worker a Secure VM names as its host.
    let has_vm = workers.iter().any(|w| {
        let vi = system_info(w);
        if !is_secure_vm(&vi) {
            return false;
        }
        let named = py_display(&vi["secure_vm"].get("host").cloned().unwrap_or(Value::Null));
        let found = hosts_named(&named);
        found.len() == 1 && found[0].id == host.id
    });
    if has_vm {
        return Json(Layer::ManageVm.image_commands(tr)).into_response();
    }
    let (u, hostname) = match ui_url(tr, &raw_url) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if hostname.contains(':') {
        return detail(StatusCode::BAD_REQUEST, tr.s("secure_vm.cmd.ipv6_ui"));
    }
    if !cashpilot_enrollment_api::cleartext::bearer_allowed(&u) {
        return detail(StatusCode::BAD_REQUEST, tr.s("secure_vm.cmd.public_http"));
    }
    let name_ok = !host.name.is_empty()
        && host.name.chars().count() <= 64
        && host
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ' ' | '-'));
    if !name_ok {
        return Json(json!({
            "error": tr.t("secure_vm.cmd.bad_host_name", json!({ "name": host.name })),
        }))
        .into_response();
    }
    Json(
        Layer::InstallVm {
            ui: &u,
            host: &host.name,
        }
        .image_commands(tr),
    )
    .into_response()
}

pub fn routes(store: Arc<ServerStore>, fixed_now: Option<DateTime<Utc>>) -> Router {
    Router::new()
        .route("/api/activity/container", get(get_activity_container))
        .route("/api/layers", get(get_layers))
        .route(
            "/api/workers/{worker_id}/runtime-choice",
            post(post_runtime_choice),
        )
        .route(
            "/api/workers/{worker_id}/secure-vm/commands",
            get(get_secure_vm_commands),
        )
        .with_state(ActivityLayersState { store, fixed_now })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fence_needs_an_applied_filter_or_the_operator_network() {
        let isolated = json!({"network":"cashpilot-isolated"});
        for (iso, expected) in [
            (
                json!({"mode":"on","fence":{"state":"applied"}}),
                json!(true),
            ),
            (
                json!({"mode":"on","fence":{"state":"failed"}}),
                json!(false),
            ),
            (
                json!({"mode":"off","fence":{"state":"applied"}}),
                json!(false),
            ),
            (json!({"mode":"on","fence":{"state":"n/a"}}), Value::Null),
            (json!({"mode":"on"}), Value::Null),
            (json!({"fence":{"state":"applied"}}), Value::Null),
        ] {
            assert_eq!(
                fence(&isolated, &json!({"isolation":iso})),
                expected,
                "{iso}"
            );
        }
        let operator = json!({"isolation":{"mode":"operator","network":"custom"}});
        assert_eq!(fence(&json!({"network":"custom"}), &operator), true);
        assert_eq!(fence(&json!({"network":"bridge"}), &operator), false);
        assert!(fence(&json!({}), &operator).is_null());
    }

    #[test]
    fn layer_commands_match_3x() {
        // Captured from app.layers_ui.commands and app.routers.secure_vm.commands
        // with a fresh layer_scripts.sha256 cache for each simulated image.
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../tests/fixtures/layer_commands_3x.json")).unwrap();
        assert_eq!(cases.len(), 4);
        for case in cases {
            let dir = tempfile::tempdir().unwrap();
            if let Some(bytes) = case["script"].as_str() {
                for file in ["cashpilot-gvisor", "cashpilot-vm"] {
                    std::fs::write(dir.path().join(file), bytes).unwrap();
                }
            }
            let version = case["version"].as_str().unwrap();
            let install = Layer::InstallVm {
                ui: "https://owner's-host:8080",
                host: "worker one",
            };
            for (key, layer) in [
                ("gvisor", Layer::Gvisor),
                ("install", install),
                ("manage", Layer::ManageVm),
            ] {
                assert_eq!(
                    layer.commands(Tr::EN, version, dir.path(), &OnceLock::new()),
                    case[key],
                    "{key} {version}"
                );
            }
        }
    }
}
