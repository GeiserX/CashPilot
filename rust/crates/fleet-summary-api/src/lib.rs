//! In-process projections over synthetic, request-local observations.
#![forbid(unsafe_code)]

mod economics;
pub mod egress;
mod isolation;
pub mod miners;
mod usage;

use axum::{
    Json, Router,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::LazyLock};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| text(v).trim().parse().ok())
        .filter(|n| n.is_finite())
}

fn round(n: f64, digits: usize) -> f64 {
    format!("{n:.digits$}").parse().unwrap_or(n)
}

fn flag(v: &Value) -> bool {
    v.as_bool() == Some(true)
        || v.as_i64() == Some(1)
        || matches!(
            text(v).trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
}

fn t(key: &str, params: &Value) -> String {
    static EN: LazyLock<Value> =
        LazyLock::new(|| serde_json::from_str(include_str!("en.json")).expect("English messages"));
    cashpilot_i18n::format_message("en", EN[key].as_str().unwrap_or(key), params)
}

fn timestamp(v: &Value) -> Option<i64> {
    let s = text(v);
    v.as_i64()
        .or_else(|| DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp()))
        .or_else(|| {
            NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|d| d.and_utc().timestamp())
        })
        .or_else(|| {
            s.parse::<NaiveDateTime>()
                .ok()
                .map(|d| d.and_utc().timestamp())
        })
}

struct Worker {
    id: i64,
    row: Value,
    phone: bool,
}
impl Worker {
    fn decode(mut row: Value) -> Option<Self> {
        let id = row["id"].as_i64()?;
        for key in ["system_info", "apps", "containers"] {
            if let Some(raw) = row[key].as_str() {
                row[key] = serde_json::from_str(raw).unwrap_or(Value::Null);
            }
        }
        let info = &row["system_info"];
        let phone = info["device_type"] == "android"
            || text(&info["os"]).trim().eq_ignore_ascii_case("android");
        Some(Self { id, row, phone })
    }
    fn info(&self) -> &Value {
        &self.row["system_info"]
    }
    fn online(&self) -> bool {
        self.row["status"] == "online"
    }
    fn name(&self) -> String {
        self.row["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("worker {}", self.id))
    }
    fn items(&self) -> &[Value] {
        array(&self.row[if self.phone { "apps" } else { "containers" }])
    }
    fn locked(&self, now: i64) -> bool {
        !flag(&self.row["key_confirmed"])
            && timestamp(&self.row["key_issued_at"])
                .is_some_and(|ts| now.saturating_sub(ts) > 86400)
    }
}

/// The same decoded snapshot can serve multiple Desktop views without HTTP.
pub struct Snapshot {
    raw: Value,
    workers: Vec<Worker>,
    now: i64,
}
impl Snapshot {
    pub fn new(mut observations: Value) -> Self {
        let now = timestamp(&observations["now"])
            .filter(|n| DateTime::<Utc>::from_timestamp(*n, 0).is_some())
            .unwrap_or(0);
        let workers = observations
            .get_mut("workers")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(|row| Worker::decode(row.take()))
            .collect();
        Self {
            raw: observations,
            workers,
            now,
        }
    }
    fn service(&self, slug: &str) -> Option<&Value> {
        array(&self.raw["services"])
            .iter()
            .find(|s| s["slug"] == slug)
    }
    pub fn summary(&self) -> Value {
        let mut online = 0;
        let mut total = 0;
        let mut running = 0;
        let mut unreachable = 0;
        let mut unseen = 0;
        let mut locked = 0;
        let mut excluded = 0;
        for worker in &self.workers {
            let items = worker.items();
            let stalled = worker.locked(self.now);
            locked += usize::from(stalled);
            if worker.online() {
                online += 1;
                total += items.len();
                running += items
                    .iter()
                    .filter(|i| {
                        if worker.phone {
                            flag(&i["running"])
                        } else {
                            i["status"] == "running"
                        }
                    })
                    .count();
            } else if stalled {
                excluded += items.len();
            } else {
                unreachable += 1;
                unseen += items.len();
            }
        }
        json!({"total_workers":self.workers.len(),"online_workers":online,"total_containers":total,
            "running_containers":running,"unreachable_workers":unreachable,"unreachable_containers":unseen,
            "locked_out_workers":locked,"locked_out_containers":excluded})
    }
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Summary,
    Economics,
    Usage,
    Egress,
    Isolation,
}

pub fn routes() -> Router {
    let mut router = Router::new();
    for (path, view) in [
        ("/api/fleet/summary", View::Summary),
        ("/api/fleet/economics", View::Economics),
        ("/api/usage", View::Usage),
        ("/api/fleet/egress-groups", View::Egress),
        ("/api/fleet/isolation-guide", View::Isolation),
    ] {
        router = router.route(
            path,
            any(move |req: Request| async move { respond(view, req) }),
        );
    }
    router
}

fn integer(key: &str, input: &str) -> Result<Option<i64>, Value> {
    let value = input.trim();
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    let digits = whole.replace('_', "");
    let valid = whole
        .split('_')
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && !fraction.is_empty()
        && fraction.bytes().all(|b| b == b'0');
    if !valid || digits.len() > 4300 {
        let (kind, msg) = if valid {
            (
                "int_parsing_size",
                "Unable to parse input string as an integer, exceeded maximum size",
            )
        } else {
            (
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            )
        };
        return Err(json!({"type":kind,"loc":["query",key],"msg":msg,"input":input}));
    }
    // Out-of-range days still clamp. An enormous worker ID cannot match a row.
    let negative = value.starts_with('-');
    let signed = if negative {
        format!("-{digits}")
    } else {
        digits
    };
    Ok(match signed.parse() {
        Ok(n) => Some(n),
        Err(_) if key == "days" => Some(if negative { 1 } else { 30 }),
        Err(_) => None,
    })
}

fn respond(view: View, mut req: Request) -> Response {
    if req.method() != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response();
    }
    let query: HashMap<_, _> =
        form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let mut errors = Vec::new();
    let mut days = 7;
    let mut id = None;
    if view == View::Usage {
        for key in ["days", "worker_id"] {
            if let Some(s) = query.get(key) {
                match integer(key, s) {
                    Ok(Some(v)) if key == "days" => days = v,
                    Ok(v) => id = v,
                    Err(e) => errors.push(e),
                }
            }
        }
    }
    if view == View::Egress
        && let Some(raw) = query.get("check_ip_quality")
        && !matches!(
            raw.to_ascii_lowercase().as_str(),
            "1" | "0" | "true" | "false" | "yes" | "no" | "on" | "off" | "t" | "f" | "y" | "n"
        )
    {
        errors.push(json!({"type":"bool_parsing","loc":["query","check_ip_quality"],"msg":"Input should be a valid boolean, unable to interpret input","input":raw}));
    }
    if !errors.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail":errors})),
        )
            .into_response();
    }
    let denied = match req.extensions().get::<Caller>().map(|c| c.role.as_str()) {
        None => Some((StatusCode::UNAUTHORIZED, "Not authenticated")),
        Some("fleet") => Some((StatusCode::FORBIDDEN, "The fleet key only enrolls workers")),
        Some("reader") if view != View::Summary => Some((StatusCode::FORBIDDEN, "Read-only token")),
        _ => None,
    };
    if let Some((code, detail)) = denied {
        return (code, Json(json!({"detail":detail}))).into_response();
    }
    let snapshot = Snapshot::new(
        req.extensions_mut()
            .remove::<Fixture>()
            .unwrap_or_default()
            .0,
    );
    Json(match view {
        View::Summary => snapshot.summary(),
        View::Usage => snapshot.usage(days, id, query.get("container").map(String::as_str)),
        View::Egress => snapshot.egress_groups(),
        View::Isolation => snapshot.isolation_guide(),
        View::Economics => snapshot.economics(),
    })
    .into_response()
}
