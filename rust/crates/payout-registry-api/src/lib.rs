//! In-process payout registry for synthetic observations.
mod observations;
mod registry;

pub use observations::{balances, candidate, receipts};
pub use registry::registry;

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

// None is a tombstone, so deleting a seed survives subsequent requests.
type Changes = BTreeMap<(String, i64), Option<Value>>;
type Shared = Arc<Mutex<Changes>>;
type Error = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Error>;

fn error(status: StatusCode, detail: &str) -> Error {
    (status, Json(json!({"detail":detail})))
}

fn owner(req: &Request) -> Result<(), Error> {
    let role = req.extensions().get::<Caller>().map(|c| c.role.as_str());
    let reason = match role {
        Some("owner") => return Ok(()),
        None => return Err(error(StatusCode::UNAUTHORIZED, "Not authenticated")),
        Some("reader") => "Read-only token",
        Some("fleet") => "The fleet key only enrolls workers",
        _ => "Owner access required",
    };
    Err(error(StatusCode::FORBIDDEN, reason))
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

fn timestamp(value: &Value) -> Option<NaiveDateTime> {
    let prefix = value.as_str()?.get(..19)?;
    NaiveDateTime::parse_from_str(&prefix.replace('T', " "), "%Y-%m-%d %H:%M:%S").ok()
}

fn now(f: &Value) -> NaiveDateTime {
    timestamp(&f["now"]).unwrap_or(chrono::DateTime::UNIX_EPOCH.naive_utc())
}

fn fixture(req: &Request) -> &Value {
    req.extensions()
        .get::<Fixture>()
        .map_or(&Value::Null, |f| &f.0)
}

fn lock(state: &Shared) -> Result<std::sync::MutexGuard<'_, Changes>, Error> {
    state
        .lock()
        .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "Backup state unavailable."))
}

async fn read_registry(State(state): State<Shared>, req: Request) -> Reply {
    owner(&req)?;
    let changes = lock(&state)?;
    Ok(Json(registry::with_changes(fixture(&req), &changes)))
}

async fn read_balances(req: Request) -> Reply {
    owner(&req)?;
    let f = fixture(&req);
    Ok(Json(balances(f, rows(&registry(f)["entries"]))))
}

async fn read_receipts(req: Request) -> Reply {
    owner(&req)?;
    let f = fixture(&req);
    Ok(Json(receipts(f, rows(&registry(f)["entries"]))))
}

fn bad_worker() -> Error {
    error(StatusCode::BAD_REQUEST, "worker_id must be a number.")
}

async fn confirm(State(state): State<Shared>, Path(slug): Path<String>, req: Request) -> Reply {
    owner(&req)?;
    let (parts, body) = req.into_parts();
    let bad_json = || error(StatusCode::BAD_REQUEST, "Expected a JSON object.");
    let bytes = to_bytes(body, 2 * 1024 * 1024)
        .await
        .map_err(|_| bad_json())?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| bad_json())?;
    if !body.is_object() {
        return Err(bad_json());
    }
    let f = parts
        .extensions
        .get::<Fixture>()
        .map_or(&Value::Null, |f| &f.0);
    if !rows(&f["services"])
        .iter()
        .any(|s| s["slug"] == slug && !registry::critical(s).is_empty())
    {
        return Err(error(
            StatusCode::NOT_FOUND,
            "This service keeps no irreplaceable state to back up.",
        ));
    }
    let id = body["worker_id"].as_i64().ok_or_else(bad_worker)?;
    let servers = registry::servers(f, &slug);
    let server = servers
        .iter()
        .find(|s| s.id == id && !s.android)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "That box does not run this service."))?;
    let record = json!({
        "method":"manual", "state_id":server.state_id,
        "confirmed_at":now(f).format("%Y-%m-%d %H:%M:%S").to_string()
    });
    lock(&state)?.insert((slug, id), Some(record));
    Ok(Json(json!({"ok":true})))
}

async fn unconfirm(State(state): State<Shared>, Path(slug): Path<String>, req: Request) -> Reply {
    owner(&req)?;
    let id = form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
        .filter(|(key, _)| key == "worker_id")
        .last()
        .and_then(|(_, value)| value.trim().parse::<i64>().ok())
        .ok_or_else(bad_worker)?;
    lock(&state)?.insert((slug, id), None);
    Ok(Json(json!({"ok":true})))
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/payout-registry", get(read_registry))
        .route("/api/payout-balances", get(read_balances))
        .route("/api/payout-receipts", get(read_receipts))
        .route(
            "/api/payout-registry/{slug}/backup-confirm",
            post(confirm).delete(unconfirm),
        )
        .with_state(Shared::default())
}
