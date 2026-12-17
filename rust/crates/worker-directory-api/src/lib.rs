//! In-memory worker directory. All identities and observations come from the fixture host.
#![forbid(unsafe_code)]

mod imports;
mod projection;
mod validation;
pub use imports::{Batch, Imports, Original};
pub use projection::{detail, list};

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{
    Extension, Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use tower::ServiceExt;
use validation::{Command, invalid, worker_id};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub worker_id: i64,
    pub command: String,
    pub slug: String,
}

#[derive(Debug)]
pub struct Error(pub StatusCode, pub Value);

impl Error {
    fn bad(msg: &str) -> Self {
        Self(StatusCode::BAD_REQUEST, json!(msg))
    }

    fn conflict(msg: &str) -> Self {
        Self(StatusCode::CONFLICT, json!(msg))
    }

    fn forbidden(msg: &str) -> Self {
        Self(StatusCode::FORBIDDEN, json!(msg))
    }

    fn missing() -> Self {
        Self(StatusCode::NOT_FOUND, json!("Worker not found"))
    }

    fn value_error(loc: Value, msg: &str) -> Self {
        Self(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!([{"loc":loc,"msg":msg,"type":"value_error"}]),
        )
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn worker(f: &Value, id: i64) -> Result<&Value, Error> {
    array(&f["workers"])
        .iter()
        .find(|w| w["id"] == id)
        .ok_or_else(Error::missing)
}

#[derive(Default)]
pub struct Directory {
    removed: BTreeMap<i64, (String, Value)>,
    pub imports: Imports,
}

impl Directory {
    /// Apply removals to a fresh observation without changing the host's input.
    /// A replacement row has a new ID and inherits costs, never managed mode.
    pub fn observations(&self, mut f: Value) -> Value {
        for (key, field) in [
            ("workers", "id"),
            ("activity", "worker_id"),
            ("proxied_copies", "worker_id"),
        ] {
            if let Some(rows) = f.get_mut(key).and_then(Value::as_array_mut) {
                rows.retain(|row| {
                    !row[field]
                        .as_i64()
                        .is_some_and(|id| self.removed.contains_key(&id))
                });
            }
        }
        if let Some(config) = f.get_mut("config").and_then(Value::as_object_mut) {
            for (cid, _) in self.removed.values() {
                config.remove(&format!("worker_{cid}_upgrade_mode"));
            }
        }
        if let Some(rows) = f.get_mut("device_identities").and_then(Value::as_array_mut) {
            for row in rows {
                if row["status"] == "active"
                    && let Some((_, at)) = row["worker_id"]
                        .as_i64()
                        .and_then(|id| self.removed.get(&id))
                {
                    row["status"] = json!("retired");
                    row["retired_at"] = at.clone();
                }
            }
        }
        f
    }

    fn remove(&mut self, f: &Value, id: i64) -> Result<Json<Value>, Error> {
        let row = worker(f, id)?;
        self.removed
            .insert(id, (text(&row["client_id"]).to_owned(), f["now"].clone()));
        Ok(Json(json!({"status":"deleted"})))
    }
}

pub type Shared = Arc<Mutex<Directory>>;

pub fn routes() -> Router {
    routes_with_state(Shared::default())
}

pub fn routes_with_state(state: Shared) -> Router {
    Router::new()
        .route("/api/workers", get(index))
        .route("/api/workers/{worker_id}", get(show).delete(delete))
        .route("/api/workers/retire", post(retire))
        .route("/api/workers/earnings-import", post(import))
        .route("/api/workers/{worker_id}/command", post(command))
        .with_state(state)
}

type User = Option<Extension<Caller>>;
type Input = Option<Extension<Fixture>>;
type Body = Result<Json<Value>, JsonRejection>;

fn fixture(input: Input) -> Value {
    input
        .map(|Extension(Fixture(value))| value)
        .unwrap_or_default()
}

fn caller(user: User) -> Result<Caller, Error> {
    user.map(|Extension(c)| c)
        .ok_or_else(|| Error(StatusCode::UNAUTHORIZED, json!("Not authenticated")))
}

fn dashboard(user: User) -> Result<Caller, Error> {
    let c = caller(user)?;
    match c.role.as_str() {
        "reader" => Err(Error::forbidden("Read-only token")),
        "fleet" => Err(Error::forbidden("The fleet key only enrolls workers")),
        "viewer" | "writer" | "owner" => Ok(c),
        _ => Err(Error::forbidden("Insufficient permissions")),
    }
}

fn owner(c: &Caller) -> Result<(), Error> {
    if c.role != "owner" {
        return Err(Error::forbidden("Owner access required"));
    }
    Ok(())
}

fn object(body: Body) -> Result<Value, Error> {
    let body = body.map(|Json(v)| v).unwrap_or_default();
    validation::object(&body).map_err(|e| invalid(vec![e]))?;
    Ok(body)
}

const IMPORT_DENIED: &str = "Importing earnings requires this worker's own key. Send a heartbeat first to complete enrollment, then retry.";
const RETIRE_DENIED: &str = "Retiring a worker requires its own key";

fn confirmed<'a>(c: &Caller, f: &'a Value, cid: &str, denied: &str) -> Result<&'a Value, Error> {
    if c.role != "worker" {
        return Err(Error::forbidden(denied));
    }
    match f["worker_auth"].as_str() {
        Some("unavailable") => {
            return Err(Error(
                StatusCode::SERVICE_UNAVAILABLE,
                json!(
                    "Fleet key not configured — set CASHPILOT_API_KEY or mount shared /fleet volume"
                ),
            ));
        }
        Some("invalid") => {
            return Err(Error(
                StatusCode::UNAUTHORIZED,
                json!("Invalid or missing per-worker key"),
            ));
        }
        None | Some("ok") => (),
        _ => return Err(Error::forbidden(denied)),
    }
    let row = worker(f, c.uid)?;
    if row["client_id"] != cid || cid == "server" || !projection::flag(&row["key_confirmed"]) {
        return Err(Error::forbidden(denied));
    }
    Ok(row)
}

async fn index(
    State(state): State<Shared>,
    user: User,
    input: Input,
) -> Result<Json<Value>, Error> {
    let c = dashboard(user)?;
    let f = state.lock().unwrap().observations(fixture(input));
    Ok(Json(list(&f, c.role == "owner")))
}

async fn show(
    State(state): State<Shared>,
    user: User,
    input: Input,
    Path(raw): Path<String>,
) -> Result<Json<Value>, Error> {
    let id = worker_id(&raw).map_err(|e| invalid(vec![e]))?;
    let c = dashboard(user)?;
    let f = state.lock().unwrap().observations(fixture(input));
    Ok(Json(detail(worker(&f, id)?, &f["now"], c.role == "owner")))
}

async fn delete(
    State(state): State<Shared>,
    user: User,
    input: Input,
    Path(raw): Path<String>,
) -> Result<Json<Value>, Error> {
    let id = worker_id(&raw).map_err(|e| invalid(vec![e]))?;
    owner(&dashboard(user)?)?;
    let mut state = state.lock().unwrap();
    let f = state.observations(fixture(input));
    state.remove(&f, id)
}

async fn retire(
    State(state): State<Shared>,
    user: User,
    input: Input,
    body: Body,
) -> Result<Json<Value>, Error> {
    let body = object(body)?;
    let cid = validation::client_id(&body)
        .map_err(|e| invalid(vec![e]))?
        .trim();
    let c = caller(user)?;
    if cid.is_empty() {
        return Err(Error::bad("client_id required"));
    }
    let mut state = state.lock().unwrap();
    let f = state.observations(fixture(input));
    let row = confirmed(&c, &f, cid, RETIRE_DENIED)?;
    if !projection::decoded(&row["system_info"])["secure_vm"].is_object() {
        return Err(Error::forbidden(
            "Only a Secure VM's worker can retire itself",
        ));
    }
    state.remove(&f, c.uid)
}

async fn import(
    State(state): State<Shared>,
    user: User,
    input: Input,
    body: Body,
) -> Result<Json<Value>, Error> {
    let body = object(body)?;
    let f = fixture(input);
    let catalog = imports::catalog(&f);
    let body = imports::parse(body, &catalog.today)?;
    let batch = Batch::validate(&catalog, body)?;
    let c = caller(user)?;
    let mut state = state.lock().unwrap();
    let f = state.observations(f);
    let row = confirmed(&c, &f, batch.client_id(), IMPORT_DENIED)?;
    let receipt = batch.commit(&mut state.imports, text(&row["client_id"]))?;
    Ok(Json(json!(receipt)))
}

/// Validate a dashboard request. No executable payload enters the intent.
pub fn validate_command(c: &Caller, f: &Value, id: i64, body: Value) -> Result<Intent, Error> {
    let (id, command) = validation::command(Ok(id), &body)?;
    intent(c, f, id, command)
}

fn intent(c: &Caller, f: &Value, id: i64, body: Command) -> Result<Intent, Error> {
    let Command {
        command,
        slug,
        updater_options,
    } = body;
    if command == "deploy" {
        owner(c)?;
        let status = array(&f["services"])
            .iter()
            .find(|s| s["slug"] == slug)
            .and_then(|s| s["status"].as_str())
            .unwrap_or_default();
        if matches!(status, "broken" | "dead" | "dropped") {
            let code = if status == "broken" {
                StatusCode::CONFLICT
            } else {
                StatusCode::GONE
            };
            return Err(Error(
                code,
                json!(format!(
                    "Service '{slug}' is no longer available for deployment ({status})"
                )),
            ));
        }
        if updater_options {
            return Err(Error::bad(
                "settle_seconds and expect_image are set by the image updater only.",
            ));
        }
    } else {
        if !matches!(c.role.as_str(), "owner" | "writer") {
            return Err(Error::forbidden("Insufficient permissions"));
        }
        if !matches!(command.as_str(), "stop" | "restart" | "start" | "remove") {
            return Err(Error::bad(&format!("Unknown command: {command}")));
        }
    }
    let row = worker(f, id)?;
    if text(&row["url"]).is_empty() {
        return Err(Error(
            StatusCode::SERVICE_UNAVAILABLE,
            json!(
                "This device only reports to CashPilot, so the server cannot deploy to it or control it. Add services in the CashPilot app on that device, or pick a Docker worker."
            ),
        ));
    }
    if row["status"] != "online" {
        return Err(Error(
            StatusCode::SERVICE_UNAVAILABLE,
            json!("Worker is offline"),
        ));
    }
    projection::check_address(text(&row["url"]))?;
    Ok(Intent {
        worker_id: id,
        command,
        slug,
    })
}

async fn command(
    State(state): State<Shared>,
    user: User,
    input: Input,
    Path(raw): Path<String>,
    body: Body,
) -> Result<Response, Error> {
    let body = body.map(|Json(v)| v).unwrap_or_default();
    let (id, command) = validation::command(worker_id(&raw), &body)?;
    let c = dashboard(user)?;
    let f = state.lock().unwrap().observations(fixture(input));
    let intent = intent(&c, &f, id, command)?;
    // Only the fixture can supply observations. Reuse the worker lifecycle
    // handler locally so a validation receipt cannot stand in for its result.
    let lifecycle = &worker(&f, id)?["lifecycle"][&intent.slug];
    if !lifecycle.is_object() || intent.command == "deploy" {
        return Ok((Extension(intent), Json(json!({"status":"validated"}))).into_response());
    }
    let slug = &intent.slug;
    if slug.is_empty()
        || !slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::bad("Invalid service slug"));
    }
    let path = format!("/api/containers/{slug}");
    let builder = if intent.command == "remove" {
        axum::http::Request::delete(path)
    } else {
        axum::http::Request::post(format!("{path}/{}", intent.command))
    };
    let request = builder
        .extension(cashpilot_worker_api::Authorized)
        .extension(cashpilot_worker_api::Fixture(
            json!({"lifecycle":lifecycle}),
        ))
        .body(axum::body::Body::empty())
        .map_err(|_| Error::bad("Invalid worker request"))?;
    let mut response = cashpilot_worker_api::routes()
        .oneshot(request)
        .await
        .unwrap();
    response.extensions_mut().insert(intent);
    Ok(response)
}
