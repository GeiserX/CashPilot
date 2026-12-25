//! Shared 3.x helpers for the S6a-1 routes: the request's message catalog
//! (`app/i18n.t`), FastAPI's error bodies, and the heartbeat readers of
//! `app/placement.py` / `app/proxies.py` the routes share.
use std::{
    collections::{BTreeMap, HashMap},
    sync::OnceLock,
};

use axum::{
    Json,
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use cashpilot_i18n::Catalog as Messages;
use cashpilot_store_server::WorkerRow;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::{Value, json};

use crate::live_routes::resolve_locale;

fn message_tables() -> &'static HashMap<&'static str, Value> {
    static TABLES: OnceLock<HashMap<&'static str, Value>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut out = HashMap::new();
        for &locale in cashpilot_catalog::LOCALES {
            if let Some(raw) = cashpilot_bundled_assets::locale_json(locale)
                && let Ok(val) = serde_json::from_slice::<Value>(raw)
            {
                out.insert(locale, val);
            }
        }
        out
    })
}

/// The request's locale (3.x `LocaleMiddleware`), as an extractor.
#[derive(Clone, Copy)]
pub(crate) struct Tr(pub &'static str);

impl Tr {
    pub(crate) const EN: Tr = Tr("en");

    pub(crate) fn messages(self) -> Messages<'static> {
        let tables = message_tables();
        let en = tables.get("en").unwrap_or(&Value::Null);
        let active = tables.get(self.0).unwrap_or(&Value::Null);
        Messages::web(self.0, en, active)
    }

    /// `app/i18n.t(key, **params)`.
    pub(crate) fn t(self, key: &str, params: Value) -> String {
        self.messages().t(key, &params)
    }

    /// `t(key)` with no parameters.
    pub(crate) fn s(self, key: &str) -> String {
        self.t(key, json!({}))
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Tr {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Tr(resolve_locale(&parts.headers)))
    }
}

/// `HTTPException(status_code, detail=...)`.
pub(crate) fn detail(status: StatusCode, detail: impl Into<Value>) -> Response {
    (status, Json(json!({ "detail": detail.into() }))).into_response()
}

/// An unhandled exception in 3.x: Starlette's plain-text 500. Used wherever 3.x
/// lets a database error raise, so a failed read never passes as empty data.
pub(crate) fn internal_error() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

/// Map any store or SQL error to 3.x's 500.
pub(crate) fn or_500<T, E>(res: Result<T, E>) -> Result<T, Response> {
    res.map_err(|_| internal_error())
}

/// FastAPI's `RequestValidationError` body (status 422).
pub(crate) fn validation(errors: Vec<Value>) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "detail": errors })),
    )
        .into_response()
}

/// One pydantic error entry. `input` is left out when `None`, as 3.x's
/// `_validation_error_handler` does under `/api/proxies`, `/api/deploy/`,
/// `/api/workers/` and `/api/services/`.
pub(crate) fn issue(loc: Value, kind: &str, msg: &str, input: Option<Value>) -> Value {
    let mut out = json!({ "type": kind, "loc": loc, "msg": msg });
    if let Some(input) = input {
        out["input"] = input;
    }
    out
}

/// A missing query or body field.
pub(crate) fn missing(loc: Value, input: Option<Value>) -> Value {
    issue(loc, "missing", "Field required", input)
}

/// Result of parsing a FastAPI lax `int` path or query parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueryInt {
    InRange(i64),
    Overflow,
    Invalid(&'static str, &'static str),
}

/// Pydantic's lax `int` parse of a path or query string value, reusing `pycompat::lax_int_str`.
pub(crate) fn parse_query_int_checked(raw: &str) -> QueryInt {
    match crate::pycompat::lax_int_str(raw) {
        Ok(v) => match v.small {
            Some(n) => QueryInt::InRange(n),
            None => QueryInt::Overflow,
        },
        Err((kind, msg)) => QueryInt::Invalid(kind, msg),
    }
}

/// Pydantic's lax `int` parse of a query string value when only an in-range `i64` is needed.
pub(crate) fn parse_query_int(raw: &str) -> Option<i64> {
    match parse_query_int_checked(raw) {
        QueryInt::InRange(v) => Some(v),
        QueryInt::Overflow | QueryInt::Invalid(_, _) => None,
    }
}

/// The last value of `name` in a raw query string (Starlette's `QueryParams`).
pub(crate) fn query_last(query: Option<&str>, name: &str) -> Option<String> {
    let mut out = None;
    for (k, v) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        if k == name {
            out = Some(v.into_owned());
        }
    }
    out
}

/// An optional `int` query field: `Ok(None)` when absent, a 422 when not an int or out of range.
pub(crate) fn query_int(
    query: Option<&str>,
    name: &str,
    with_input: bool,
) -> Result<Option<i64>, Response> {
    let Some(raw) = query_last(query, name) else {
        return Ok(None);
    };
    match parse_query_int_checked(&raw) {
        QueryInt::InRange(v) => Ok(Some(v)),
        QueryInt::Overflow => Err(validation(vec![issue(
            json!(["query", name]),
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
            with_input.then(|| json!(raw)),
        )])),
        QueryInt::Invalid(kind, msg) => Err(validation(vec![issue(
            json!(["query", name]),
            kind,
            msg,
            with_input.then(|| json!(raw)),
        )])),
    }
}

/// `_json(raw, fallback)` of `app/placement.py`.
pub(crate) fn parse_json_list(raw: &str) -> Vec<Value> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(a)) => a,
        _ => Vec::new(),
    }
}

/// `placement.system_info(worker)`.
pub(crate) fn system_info(w: &WorkerRow) -> Value {
    crate::placement::decode_info_lossy(Some(&w.system_info_json))
}

/// `placement.is_android`.
pub(crate) fn is_android(info: &Value) -> bool {
    info.get("device_type").and_then(Value::as_str) == Some("android")
        || py_str(info.get("os")).trim().to_lowercase() == "android"
}

/// `placement.is_desktop`.
pub(crate) fn is_desktop(info: &Value) -> bool {
    info.get("device_type").and_then(Value::as_str) == Some("desktop")
}

/// Python truthiness of a JSON value.
pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// `str(x or "")` of a JSON value.
pub(crate) fn py_str(v: Option<&Value>) -> String {
    match v {
        Some(v) if truthy(Some(v)) => match v {
            Value::String(s) => s.clone(),
            Value::Bool(true) => "True".to_owned(),
            other => other.to_string(),
        },
        _ => String::new(),
    }
}

fn proxied_malformed(info: &Value) -> bool {
    let Some(entries) = info.get("proxied") else {
        return false;
    };
    let Some(list) = entries.as_array() else {
        return true;
    };
    list.iter().any(|e| {
        !e.is_object()
            || e.get("slug")
                .is_some_and(|s| !s.is_null() && !s.is_string())
            || e.get("service")
                .is_some_and(|s| !s.is_null() && !s.is_string())
    })
}

/// `placement.heartbeat_partial`.
pub(crate) fn heartbeat_partial(info: &Value) -> bool {
    info.get("containers_listed") == Some(&Value::Bool(false))
        || info.get("proxied_listed") == Some(&Value::Bool(false))
        || proxied_malformed(info)
        || info.get("routes_read") == Some(&Value::Bool(false))
}

/// `proxies.proxied_entries`.
pub(crate) fn proxied_entries(info: &Value) -> Vec<Value> {
    let Some(list) = info.get("proxied").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter(|e| {
            e.is_object()
                && e.get("slug").is_none_or(|s| s.is_null() || s.is_string())
                && e.get("service")
                    .is_none_or(|s| s.is_null() || s.is_string())
        })
        .cloned()
        .collect()
}

/// `egress.container_slug`.
pub(crate) fn container_slug(c: &Value) -> String {
    let slug = py_str(c.get("slug"));
    if slug.is_empty() {
        py_str(c.get("service"))
    } else {
        slug
    }
}

/// `proxies.routed_entries(worker)`.
pub(crate) fn routed_entries(info: &Value) -> Vec<Value> {
    proxied_entries(info)
        .into_iter()
        .filter(|e| e.get("routed") == Some(&Value::Bool(true)))
        .collect()
}

/// One row of `placement.reported`.
#[derive(Clone, Debug)]
pub(crate) struct Reported {
    pub slug: String,
    pub worker_id: i64,
    pub worker: String,
    pub status: String,
}

/// `worker.get("name") or str(worker.get("id"))`.
fn reported_name(w: &WorkerRow) -> String {
    if w.name.is_empty() {
        w.id.to_string()
    } else {
        w.name.clone()
    }
}

/// `placement.reported(workers)`. `apps` is read from the raw rows.
pub(crate) fn reported(workers: &[WorkerRow], apps: &BTreeMap<i64, String>) -> Vec<Reported> {
    let mut out = Vec::new();
    for w in workers {
        let info = system_info(w);
        if is_android(&info) {
            let raw = apps.get(&w.id).map_or("[]", String::as_str);
            for app in parse_json_list(raw) {
                if app.is_object() && truthy(app.get("slug")) {
                    let status = match app.get("running") {
                        None | Some(Value::Null) => "unknown",
                        r if truthy(r) => "running",
                        _ => "stopped",
                    };
                    out.push(Reported {
                        slug: py_str(app.get("slug")),
                        worker_id: w.id,
                        worker: reported_name(w),
                        status: status.to_owned(),
                    });
                }
            }
            continue;
        }
        for c in parse_json_list(&w.containers_json) {
            if c.is_object()
                && truthy(c.get("slug"))
                && c.get("status").and_then(Value::as_str) != Some("missing")
            {
                let status = py_str(c.get("status"));
                out.push(Reported {
                    slug: py_str(c.get("slug")),
                    worker_id: w.id,
                    worker: reported_name(w),
                    status: if status.is_empty() {
                        "unknown".to_owned()
                    } else {
                        status
                    },
                });
            }
        }
        for e in routed_entries(&info) {
            if e.get("status").and_then(Value::as_str) == Some("missing") {
                continue;
            }
            let status = py_str(e.get("status"));
            out.push(Reported {
                slug: match e.get("slug") {
                    Some(Value::String(s)) => s.clone(),
                    _ => "None".to_owned(),
                },
                worker_id: w.id,
                worker: reported_name(w),
                status: if status.is_empty() {
                    "unknown".to_owned()
                } else {
                    status
                },
            });
        }
    }
    out
}

/// `placement.runs_on(workers)`: slug -> one row per worker, sorted by name.
pub(crate) fn runs_on(
    workers: &[WorkerRow],
    apps: &BTreeMap<i64, String>,
) -> BTreeMap<String, Vec<Reported>> {
    let mut by_slug: BTreeMap<String, Vec<Reported>> = BTreeMap::new();
    for row in reported(workers, apps) {
        let seen = by_slug.entry(row.slug.clone()).or_default();
        match seen.iter_mut().find(|r| r.worker_id == row.worker_id) {
            None => seen.push(row),
            Some(current) if current.status != "running" && row.status == "running" => {
                *current = row;
            }
            Some(_) => {}
        }
    }
    for rows in by_slug.values_mut() {
        rows.sort_by_key(|r| r.worker.to_lowercase());
    }
    by_slug
}

/// The `apps` column of every worker (Android app reports).
pub(crate) fn worker_apps(
    store: &cashpilot_store_server::ServerStore,
) -> Result<BTreeMap<i64, String>, rusqlite::Error> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare("SELECT id, COALESCE(apps, '[]') FROM workers")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect()
    })
}

/// `database.list_workers()`: every worker, `ORDER BY name` as 3.x reads them.
pub(crate) fn list_workers(
    store: &cashpilot_store_server::ServerStore,
) -> Result<Vec<WorkerRow>, rusqlite::Error> {
    store.with_connection(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(client_id, ''), COALESCE(name, ''), COALESCE(url, ''), \
             COALESCE(status, ''), COALESCE(containers, '[]'), COALESCE(system_info, '{}'), \
             last_heartbeat FROM workers ORDER BY name",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(WorkerRow {
                id: row.get(0)?,
                client_id: row.get(1)?,
                name: row.get(2)?,
                url: row.get(3)?,
                status: row.get(4)?,
                containers_json: row.get(5)?,
                system_info_json: row.get(6)?,
                last_heartbeat: row.get(7)?,
            })
        })?;
        rows.collect()
    })
}

/// `placement._sqlite_time(value)`.
pub(crate) fn sqlite_time(value: Option<&str>) -> Option<DateTime<Utc>> {
    let v = value?;
    if v.chars().count() < 19 {
        return None;
    }
    let head: String = v.chars().take(19).collect();
    NaiveDateTime::parse_from_str(&head.replace(' ', "T"), "%Y-%m-%dT%H:%M:%S")
        .ok()
        .map(|n| n.and_utc())
}

/// `str(w.get("name") or f"worker {w['id']}")`.
pub(crate) fn worker_label(w: &WorkerRow) -> String {
    if w.name.is_empty() {
        format!("worker {}", w.id)
    } else {
        w.name.clone()
    }
}

/// The `features` a worker's last heartbeat listed (`_worker_features`).
pub(crate) fn worker_features(info: &Value) -> Vec<String> {
    info.get("features")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|f| match f {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Python's `str[:n]`: the first `n` characters, never a byte cut.
pub(crate) fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Python's `json` error text for the serde error FastAPI's body parse would
/// have raised (the few shapes a browser or a script sends).
fn python_json_error(e: &serde_json::Error) -> String {
    let text = e.to_string();
    let head = text.split(" at line ").next().unwrap_or(&text);
    match head {
        "key must be a string" => "Expecting property name enclosed in double quotes",
        "trailing characters" => "Extra data",
        "expected `,` or `}`" | "expected `,` or `]`" => "Expecting ',' delimiter",
        "expected `:`" => "Expecting ':' delimiter",
        "control character (\\u0000-\\u001F) found while parsing a string" => {
            "Invalid control character at"
        }
        _ => "Expecting value",
    }
    .to_owned()
}

/// FastAPI's body read for a pydantic model: a JSON object, or the 422 it answers.
/// `with_input` is false under the paths whose 422 drops `input` and `ctx`.
pub(crate) fn model_body(
    headers: &axum::http::HeaderMap,
    bytes: &[u8],
    with_input: bool,
) -> Result<serde_json::Map<String, Value>, Response> {
    let mut errors = Vec::new();
    match model_body_into(headers, bytes, with_input, &mut errors)? {
        Some(map) => Ok(map),
        None => Err(validation(errors)),
    }
}

/// Like [`model_body`], but integrates with earlier path/query errors:
/// malformed JSON (`json_invalid`) clears earlier errors and returns `Err(Response)`
/// immediately, matching FastAPI; missing or non-JSON/non-object bodies push into
/// `errors` and return `Ok(None)` so path/query and body errors are reported together.
pub(crate) fn model_body_into(
    headers: &axum::http::HeaderMap,
    bytes: &[u8],
    with_input: bool,
    errors: &mut Vec<Value>,
) -> Result<Option<serde_json::Map<String, Value>>, Response> {
    if bytes.is_empty() {
        errors.push(missing(json!(["body"]), with_input.then_some(Value::Null)));
        return Ok(None);
    }
    if !crate::pycompat::is_json_content_type(headers) {
        errors.push(issue(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
            with_input.then(|| Value::String(String::from_utf8_lossy(bytes).into_owned())),
        ));
        return Ok(None);
    }
    let input: Value = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(e) => {
            errors.clear();
            let offset: usize = bytes
                .split(|b| *b == b'\n')
                .take(e.line().saturating_sub(1))
                .map(|line| String::from_utf8_lossy(line).chars().count() + 1)
                .sum::<usize>()
                + e.column().saturating_sub(1);
            let mut err = issue(
                json!(["body", offset]),
                "json_invalid",
                "JSON decode error",
                with_input.then(|| json!({})),
            );
            if with_input {
                err["ctx"] = json!({ "error": python_json_error(&e) });
            }
            return Err(validation(vec![err]));
        }
    };
    match input {
        Value::Object(m) => Ok(Some(m)),
        other => {
            errors.push(issue(
                json!(["body"]),
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
                with_input.then_some(other),
            ));
            Ok(None)
        }
    }
}

/// A `str` model field: the value, its default when absent, or a 422 entry.
pub(crate) fn str_field(
    body: &serde_json::Map<String, Value>,
    name: &str,
    default: Option<&str>,
    with_input: bool,
    errors: &mut Vec<Value>,
) -> String {
    match body.get(name) {
        None => {
            if let Some(d) = default {
                return d.to_owned();
            }
            errors.push(missing(
                json!(["body", name]),
                with_input.then(|| Value::Object(body.clone())),
            ));
            String::new()
        }
        Some(Value::String(s)) => s.clone(),
        Some(other) => {
            errors.push(issue(
                json!(["body", name]),
                "string_type",
                "Input should be a valid string",
                with_input.then(|| other.clone()),
            ));
            String::new()
        }
    }
}

/// Python's `str(value)` / `repr` of a JSON value, for messages and stored text.
pub(crate) fn py_display(v: &Value) -> String {
    match v {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

fn py_repr(v: &Value) -> String {
    match v {
        Value::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{}: {}", py_repr(&Value::String(k.clone())), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => py_display(other),
    }
}

/// Python's `str.isprintable()` for one character (no Unicode tables in std:
/// controls, separators other than the ASCII space, format characters,
/// private use and noncharacters are not printable).
pub(crate) fn py_isprintable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    let u = c as u32;
    let format = matches!(u,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
        | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F);
    let private = matches!(u, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD);
    let nonchar = (0xFDD0..=0xFDEF).contains(&u) || (u & 0xFFFE) == 0xFFFE;
    !(format || private || nonchar)
}

/// `d.get(key, default)`: the value when the key is present (`null` included).
pub(crate) fn get_or(obj: &Value, key: &str, default: Value) -> Value {
    obj.get(key).cloned().unwrap_or(default)
}

/// `i18n.reword(text, wired)`: a worker's reason in the reader's locale when it
/// sent a `reason.*` key this release knows with every argument it needs, else
/// `text` as the worker sent it.
pub(crate) fn reword(tr: Tr, text: Option<&Value>, wired: Option<&Value>) -> Value {
    let text = text.cloned().unwrap_or(Value::Null);
    let Some(Value::Object(wired)) = wired else {
        return text;
    };
    let Some(key) = wired.get("code").and_then(Value::as_str) else {
        return text;
    };
    let english = message_tables()
        .get("en")
        .and_then(|en| en.get(key))
        .and_then(Value::as_str);
    let Some(english) = english.filter(|_| key.starts_with("reason.")) else {
        return text;
    };
    let Some(Value::Object(params)) = wired.get("params") else {
        return text;
    };
    if !params.values().all(|v| v.is_string() || v.is_number()) {
        return text;
    }
    // The argument names the message reads: `{name}` and `{name, plural, ...}`.
    let names = regex::Regex::new(r"\{\s*([A-Za-z_][A-Za-z0-9_]*)\s*[,}]").map(|re| {
        re.captures_iter(english)
            .map(|c| c[1].to_owned())
            .collect::<Vec<_>>()
    });
    match names {
        Ok(names) if names.iter().all(|n| params.contains_key(n)) => {
            Value::String(tr.t(key, Value::Object(params.clone())))
        }
        _ => text,
    }
}

/// Pydantic's lax `bool` (`StrictBool` when `strict`).
fn lax_bool(v: &Value, strict: bool) -> Result<bool, (&'static str, &'static str)> {
    const TYPE: (&str, &str) = ("bool_type", "Input should be a valid boolean");
    const PARSE: (&str, &str) = (
        "bool_parsing",
        "Input should be a valid boolean, unable to interpret input",
    );
    match v {
        Value::Bool(b) => Ok(*b),
        _ if strict => Err(TYPE),
        Value::Number(n) => match n.as_f64() {
            Some(0.0) => Ok(false),
            Some(1.0) => Ok(true),
            _ => Err(PARSE),
        },
        Value::String(s) => match s.to_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            _ => Err(PARSE),
        },
        _ => Err(TYPE),
    }
}

/// Pydantic's lax `int`.
pub(crate) fn lax_int(v: &Value) -> Result<i64, (&'static str, &'static str)> {
    match v {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else {
                match n.as_f64() {
                    Some(f) if f.fract() == 0.0 && f.abs() < 9.2e18 => Ok(f as i64),
                    _ => Err((
                        "int_from_float",
                        "Input should be a valid integer, got a number with a fractional part",
                    )),
                }
            }
        }
        Value::String(s) => parse_query_int(s).ok_or((
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        )),
        _ => Err(("int_type", "Input should be a valid integer")),
    }
}

/// The type check of one model field, as pydantic runs it. `kind` is one of
/// `str?`, `int?`, `bool`, `strictbool`, `list[str]?`, `dict[str,str]`,
/// `dict[str,str]?`, `object?`. Absent fields are not checked. `key_loc`
/// replaces a dict key in the `loc` (3.x's `<environment key>`).
pub(crate) fn check_field(
    body: &serde_json::Map<String, Value>,
    name: &str,
    kind: &str,
    with_input: bool,
    key_loc: Option<&str>,
    errors: &mut Vec<Value>,
) {
    let Some(v) = body.get(name) else {
        return;
    };
    let optional = kind.ends_with('?');
    if optional && v.is_null() {
        return;
    }
    let mut push = |loc: Value, (t, m): (&str, &str), input: &Value| {
        errors.push(issue(loc, t, m, with_input.then(|| input.clone())));
    };
    let loc = json!(["body", name]);
    match kind.trim_end_matches('?') {
        "str" if !v.is_string() => push(loc, ("string_type", "Input should be a valid string"), v),
        "int" => {
            if let Err(e) = lax_int(v) {
                push(loc, e, v);
            }
        }
        "bool" | "strictbool" => {
            if let Err(e) = lax_bool(v, kind == "strictbool") {
                push(loc, e, v);
            }
        }
        "list[str]" => match v.as_array() {
            None => push(loc, ("list_type", "Input should be a valid list"), v),
            Some(items) => {
                for (i, item) in items.iter().enumerate() {
                    if !item.is_string() {
                        push(
                            json!(["body", name, i]),
                            ("string_type", "Input should be a valid string"),
                            item,
                        );
                    }
                }
            }
        },
        "dict[str,str]" => match v.as_object() {
            None => push(loc, ("dict_type", "Input should be a valid dictionary"), v),
            Some(map) => {
                for (k, item) in map {
                    if !item.is_string() {
                        let key = key_loc.map_or_else(|| json!(k), |l| json!(l));
                        push(
                            json!(["body", name, key]),
                            ("string_type", "Input should be a valid string"),
                            item,
                        );
                    }
                }
            }
        },
        "object" if !v.is_object() => push(
            loc,
            (
                "model_attributes_type",
                "Input should be a valid dictionary or object to extract fields from",
            ),
            v,
        ),
        _ => {}
    }
}

/// Python's `str.isspace()` for one character.
pub(crate) fn py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

/// Python's `str.strip()`.
pub(crate) fn py_strip(s: &str) -> &str {
    s.trim_matches(py_space)
}

/// Python's `str.splitlines()`.
pub(crate) fn py_splitlines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let is_break = matches!(
            c,
            '\n' | '\r'
                | '\u{0b}'
                | '\u{0c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !is_break {
            continue;
        }
        out.push(&text[start..i]);
        let mut end = i + c.len_utf8();
        if c == '\r'
            && let Some((j, '\n')) = chars.peek().copied()
        {
            chars.next();
            end = j + 1;
        }
        start = end;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Python's `int(text)` of a string: `None` where it raises `ValueError`.
pub(crate) fn py_int_text(text: &str) -> Option<i64> {
    let t = py_strip(text);
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if digits.is_empty()
        || !digits.chars().all(|c| c.is_ascii_digit() || c == '_')
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    t.replace('_', "").parse().ok()
}

/// Python's `int(value)` of a JSON value: `None` where it raises.
pub(crate) fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && f.abs() < 9.2e18)
                .map(|f| f.trunc() as i64)
        }),
        Value::String(s) => py_int_text(s),
        _ => None,
    }
}

/// Python's `float(value)` of a JSON value: `None` where it raises.
pub(crate) fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = py_strip(s).to_ascii_lowercase();
            let (neg, body) = match t.as_bytes().first() {
                Some(b'-') => (true, &t[1..]),
                Some(b'+') => (false, &t[1..]),
                _ => (false, t.as_str()),
            };
            match body {
                "inf" | "infinity" => Some(if neg {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }),
                "nan" => Some(f64::NAN),
                body if !body.is_empty()
                    && body.bytes().all(|b| {
                        b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'+' | b'-' | b'_')
                    }) =>
                {
                    let bytes = body.as_bytes();
                    for (i, &b) in bytes.iter().enumerate() {
                        if b == b'_'
                            && (i == 0
                                || i + 1 >= bytes.len()
                                || !bytes[i - 1].is_ascii_digit()
                                || !bytes[i + 1].is_ascii_digit())
                        {
                            return None;
                        }
                    }
                    let cleaned: String = t.chars().filter(|&c| c != '_').collect();
                    cleaned.parse().ok()
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Python's `x == 0` for the values a JSON body can hold (`False == 0` too).
pub(crate) fn py_is_zero(v: &Value) -> bool {
    match v {
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        _ => false,
    }
}

/// `hashlib.shake_256(data).hexdigest(n)`.
pub(crate) fn shake256_hex(data: &[u8], n: usize) -> String {
    const RC: [u64; 24] = [
        0x0000000000000001,
        0x0000000000008082,
        0x800000000000808A,
        0x8000000080008000,
        0x000000000000808B,
        0x0000000080000001,
        0x8000000080008081,
        0x8000000000008009,
        0x000000000000008A,
        0x0000000000000088,
        0x0000000080008009,
        0x000000008000000A,
        0x000000008000808B,
        0x800000000000008B,
        0x8000000000008089,
        0x8000000000008003,
        0x8000000000008002,
        0x8000000000000080,
        0x000000000000800A,
        0x800000008000000A,
        0x8000000080008081,
        0x8000000000008080,
        0x0000000080000001,
        0x8000000080008008,
    ];
    const ROT: [u32; 25] = [
        0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56,
        14,
    ];
    fn keccak(a: &mut [u64; 25]) {
        for rc in RC {
            let mut c = [0u64; 5];
            for x in 0..5 {
                c[x] = a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20];
            }
            for x in 0..5 {
                let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
                for y in 0..5 {
                    a[x + 5 * y] ^= d;
                }
            }
            let mut b = [0u64; 25];
            for x in 0..5 {
                for y in 0..5 {
                    b[y + 5 * ((2 * x + 3 * y) % 5)] = a[x + 5 * y].rotate_left(ROT[x + 5 * y]);
                }
            }
            for x in 0..5 {
                for y in 0..5 {
                    a[x + 5 * y] =
                        b[x + 5 * y] ^ (!b[(x + 1) % 5 + 5 * y] & b[(x + 2) % 5 + 5 * y]);
                }
            }
            a[0] ^= rc;
        }
    }
    const RATE: usize = 136;
    let mut state = [0u64; 25];
    let mut padded = data.to_vec();
    padded.push(0x1F);
    while !padded.len().is_multiple_of(RATE) {
        padded.push(0);
    }
    let last = padded.len() - 1;
    padded[last] |= 0x80;
    for block in padded.chunks(RATE) {
        for (i, lane) in block.chunks(8).enumerate() {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(lane);
            state[i] ^= u64::from_le_bytes(buf);
        }
        keccak(&mut state);
    }
    let mut out = Vec::with_capacity(n);
    loop {
        for lane in state.iter().take(RATE / 8) {
            for byte in lane.to_le_bytes() {
                if out.len() == n {
                    return hex::encode(out);
                }
                out.push(byte);
            }
        }
        keccak(&mut state);
    }
}

/// One SQL column as the JSON 3.x's `dict(row)` would serialize.
pub(crate) fn sql_value(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<Value> {
    use rusqlite::types::ValueRef;
    Ok(match r.get_ref(i)? {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => json!(n),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        ValueRef::Blob(b) => json!(String::from_utf8_lossy(b)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shake256_matches_hashlib() {
        // hashlib.shake_256(b"abc").hexdigest(20)
        assert_eq!(
            shake256_hex(b"abc", 20),
            "483366601360a8771c6863080cc4114d8db44530"
        );
        // A multi-block input: the last 20 hex of shake_256(b"x" * 300).hexdigest(150).
        let long = shake256_hex(&[b'x'; 300], 150);
        assert_eq!(&long[long.len() - 20..], "529d006c2f7f700fbe92");
    }

    #[test]
    fn take_chars_cuts_on_characters() {
        assert_eq!(take_chars("a€€€", 2), "a€");
        assert_eq!(take_chars("ab", 5), "ab");
    }

    #[test]
    fn query_int_accepts_integral_decimals_and_handles_overflow() {
        assert_eq!(parse_query_int_checked("1.0"), QueryInt::InRange(1));
        assert_eq!(parse_query_int_checked("-42.00"), QueryInt::InRange(-42));
        assert!(matches!(
            parse_query_int_checked("1.5"),
            QueryInt::Invalid("int_parsing", _)
        ));
        assert_eq!(
            parse_query_int_checked("99999999999999999999"),
            QueryInt::Overflow
        );
        assert_eq!(
            query_int(Some("worker_id=7.0"), "worker_id", true).unwrap(),
            Some(7)
        );
        let err = query_int(Some("worker_id=1.5"), "worker_id", true).unwrap_err();
        assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let overflow =
            query_int(Some("worker_id=99999999999999999999"), "worker_id", true).unwrap_err();
        assert_eq!(overflow.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn py_float_accepts_python_underscores_with_placement_checks() {
        assert_eq!(py_float(&json!("1_000")), Some(1000.0));
        assert_eq!(py_float(&json!("1_000.5_0")), Some(1000.5));
        assert_eq!(py_float(&json!("+1_0e1_0")), Some(1e11));
        assert_eq!(py_float(&json!("-2_5.5")), Some(-25.5));
        for bad in [
            "_100", "100_", "1__000", "1_.0", "1._0", "1_e2", "1e_2", "1e+_2",
        ] {
            assert_eq!(py_float(&json!(bad)), None, "expected None for {bad:?}");
        }
    }
}
