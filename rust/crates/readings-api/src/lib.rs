//! Offline readings and reminder routes for synthetic observations only.
mod address;
mod balances;
mod producer;

pub use balances::{
    exchange_rates, latest, movement, movement_with_history, movement_with_history_and_payouts,
    per_node,
};
pub use producer::{Baselines, producer_state};

use std::sync::{Arc, Mutex};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{StatusCode, Uri, header},
    response::IntoResponse,
    routing::{get, post},
};
use cashpilot_income_export::TAX_REMINDER_KEY;
use chrono::{DateTime, NaiveDate};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

#[derive(Clone, Default)]
pub struct Memory {
    traffic: Arc<Mutex<Baselines>>,
    reminder: Arc<Mutex<Reminder>>,
}

#[derive(Clone, Default, Debug)]
pub struct Reminder {
    pub done_on: Option<String>,
    pub audit: Vec<Value>,
}

impl Memory {
    /// Inspect the synthetic config value and the audit calls without adding a read route.
    pub fn reminder(&self) -> Reminder {
        self.reminder.lock().unwrap().clone()
    }
}

type Error = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Error>;
type User = Option<Extension<Caller>>;
type Input = Option<Extension<Fixture>>;

fn error(status: StatusCode, detail: &str) -> Error {
    (status, Json(json!({"detail":detail})))
}

fn authorize(user: User, owner: bool) -> Result<Caller, Error> {
    let Some(Extension(user)) = user else {
        return Err(error(StatusCode::UNAUTHORIZED, "Not authenticated"));
    };
    let reason = match user.role.as_str() {
        "reader" => "Read-only token",
        "fleet" => "The fleet key only enrolls workers",
        "owner" => return Ok(user),
        _ if owner => "Owner access required",
        _ => return Ok(user),
    };
    Err(error(StatusCode::FORBIDDEN, reason))
}

fn fixture(input: Input) -> Value {
    input
        .map(|Extension(Fixture(value))| value)
        .unwrap_or_default()
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn now(data: &Value) -> f64 {
    data["now"].as_f64().unwrap_or_default()
}

fn today(data: &Value) -> NaiveDate {
    DateTime::from_timestamp(now(data).floor() as i64, 0)
        .unwrap_or_default()
        .date_naive()
}

async fn earnings(user: User, input: Input) -> Reply {
    authorize(user, false)?;
    Ok(Json(latest(rows(&fixture(input)["earnings"]))))
}

async fn rates(user: User, input: Input) -> Reply {
    authorize(user, false)?;
    let data = fixture(input);
    Ok(Json(exchange_rates(&data["rates"], now(&data))))
}

async fn nodes(user: User, Path(slug): Path<String>, input: Input) -> Reply {
    authorize(user, true)?;
    let data = fixture(input);
    Ok(Json(per_node(
        &data["services"][&slug],
        &data["per_node"][&slug],
    )))
}

// FastAPI validates the last scalar before entering the endpoint. Service
// paths omit the rejected value and context from validation errors.
fn worker_id(uri: &Uri) -> Result<Option<i64>, Error> {
    let Some((_, input)) = form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(key, _)| key == "worker_id")
        .last()
    else {
        return Ok(None);
    };
    let text = input.trim();
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let unsigned = whole.strip_prefix(['+', '-']).unwrap_or(whole);
    let valid = unsigned
        .split('_')
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && !fraction.is_empty()
        && fraction.bytes().all(|b| b == b'0');
    let digits = whole.replace('_', "");
    let (kind, msg) = if !valid {
        (
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        )
    } else if digits.trim_start_matches(['+', '-']).len() > 4300 {
        (
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
        )
    } else if let Ok(id) = digits.parse() {
        return Ok(Some(id));
    } else {
        // No signed 64-bit worker can match this otherwise valid integer.
        return Ok(Some(i64::MIN));
    };
    Err((
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"detail":[
            {"type":kind, "loc":["query","worker_id"], "msg":msg}
        ]})),
    ))
}

async fn producer(
    user: User,
    Path(slug): Path<String>,
    uri: Uri,
    input: Input,
    State(memory): State<Memory>,
) -> Reply {
    let worker = worker_id(&uri)?;
    authorize(user, false)?;
    let data = fixture(input);
    let mut baselines = memory.traffic.lock().unwrap();
    producer_state(&data, &slug, worker, &mut baselines)
        .map(Json)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, &format!("Unknown service '{slug}'")))
}

async fn done(user: User, input: Input, State(memory): State<Memory>) -> Reply {
    let caller = authorize(user, true)?;
    let data = fixture(input);
    let date = data["obligations_today"]
        .as_str()
        .and_then(|s| s.parse::<NaiveDate>().ok())
        .unwrap_or_else(|| today(&data))
        .to_string();
    let mut reminder = memory.reminder.lock().unwrap();
    reminder.done_on = Some(date.clone());
    reminder.audit.push(json!({
        "action":"tax_reminder_done", "target":TAX_REMINDER_KEY, "result":"ok",
        "actor":{"uid":caller.uid, "role":caller.role}, "detail":date
    }));
    Ok(Json(json!({"done_on":date})))
}

fn method_error(allow: &'static str) -> impl IntoResponse {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, allow)],
        Json(json!({"detail":"Method Not Allowed"})),
    )
}

async fn get_only() -> impl IntoResponse {
    method_error("GET")
}

pub fn routes() -> Router {
    routes_with_memory(Memory::default())
}

pub fn routes_with_memory(memory: Memory) -> Router {
    Router::new()
        .route(
            "/api/earnings",
            get(earnings).head(get_only).fallback(get_only),
        )
        .route(
            "/api/exchange-rates",
            get(rates).head(get_only).fallback(get_only),
        )
        .route(
            "/api/services/{slug}/per-node-earnings",
            get(nodes).head(get_only).fallback(get_only),
        )
        .route(
            "/api/services/{slug}/producer-state",
            get(producer).head(get_only).fallback(get_only),
        )
        .route(
            "/api/reminders/tax-export/done",
            post(done).fallback(|| async { method_error("POST") }),
        )
        .with_state(memory)
}
