//! In-memory public enrollment metadata for synthetic scenarios only.
#![forbid(unsafe_code)]

pub mod model;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, State, rejection::JsonRejection},
    http::{StatusCode, Uri, request::Parts},
    routing::get,
};
use chrono::{DateTime, Utc};
use model::{MAX_LIVE, Mode, Record, Worker, key_status, valid_name};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

type Error = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, Error>;

fn error(status: StatusCode, detail: &str) -> Error {
    (status, Json(json!({"detail":detail})))
}

fn unsupported() -> Error {
    error(
        StatusCode::NOT_IMPLEMENTED,
        "Only synthetic enrollment metadata is supported.",
    )
}

fn invalid() -> Error {
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "Invalid enrollment metadata.",
    )
}

fn missing() -> Error {
    error(StatusCode::NOT_FOUND, "Enrollment token not found.")
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Observations {
    configured: bool,
    from_env: bool,
    metadata_only: bool,
    audit_ok: Option<bool>,
    now: Option<i64>,
    records: Vec<Record>,
    workers: Vec<Worker>,
}

// Run the owner check before extracting path parameters or reading a body.
impl<S: Send + Sync> FromRequestParts<S> for Observations {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Error> {
        let role = parts.extensions.get::<Caller>().map(|c| c.role.as_str());
        let denied = match role {
            None => return Err(error(StatusCode::UNAUTHORIZED, "Not authenticated")),
            Some("reader") => Some("Read-only token"),
            Some("fleet") => Some("The fleet key only enrolls workers"),
            Some("owner") => None,
            _ => Some("Owner access required"),
        };
        if let Some(message) = denied {
            return Err(error(StatusCode::FORBIDDEN, message));
        }
        match parts.extensions.remove::<Fixture>() {
            None | Some(Fixture(Value::Null)) => Ok(Self::default()),
            Some(Fixture(value)) => serde_json::from_value(value).map_err(|_| invalid()),
        }
    }
}

type Records = BTreeMap<i64, Record>;

#[derive(Clone, Default)]
struct Store(Arc<Mutex<Option<Records>>>);

impl Store {
    // Seed once. Cap checks, ID selection, insertion and revocation share a single lock.
    fn with_records(
        &self,
        f: Observations,
        op: impl FnOnce(&mut Records, i64, &[Worker]) -> Reply,
    ) -> Reply {
        let now = f
            .now
            .filter(|&t| DateTime::<Utc>::from_timestamp(t, 0).is_some())
            .ok_or_else(invalid)?;
        let mut store = self
            .0
            .lock()
            .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "Metadata unavailable."))?;
        if let Some(records) = store.as_mut() {
            return op(records, now, &f.workers);
        }
        let mut records = Records::new();
        for record in f.records {
            if !record.valid() || records.insert(record.id, record).is_some() {
                return Err(invalid());
            }
        }
        op(store.insert(records), now, &f.workers)
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/fleet/api-key", get(status).head(unsupported_method))
        .route(
            "/api/fleet/enrollment-tokens",
            get(list).post(create).head(unsupported_method),
        )
        .route(
            "/api/fleet/enrollment-tokens/{token_id}",
            get(detail).delete(revoke).head(unsupported_method),
        )
        .with_state(Store::default())
}

async fn unsupported_method() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn status(f: Observations) -> Json<Value> {
    Json(key_status(f.configured, f.from_env))
}

async fn list(f: Observations, State(store): State<Store>) -> Reply {
    store.with_records(f, |records, now, _| {
        Ok(Json(Value::Array(
            records
                .values()
                .rev()
                .take(50)
                .map(|r| r.view(now))
                .collect(),
        )))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    #[serde(default = "announce")]
    upgrade_mode: String,
    #[serde(default)]
    ui_url: String,
    #[serde(default)]
    address: String,
}

fn announce() -> String {
    "announce".into()
}

async fn create(
    f: Observations,
    State(store): State<Store>,
    body: Result<Json<Create>, JsonRejection>,
) -> Reply {
    if !f.configured {
        return Err(error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Fleet key not configured — set CASHPILOT_API_KEY or mount shared /fleet volume",
        ));
    }
    if !f.metadata_only {
        return Err(unsupported());
    }
    let Json(body) = body.map_err(|_| invalid())?;
    if !body.ui_url.is_empty() || !body.address.is_empty() {
        return Err(invalid());
    }
    let mode = match body.upgrade_mode.as_str() {
        "announce" => Mode::Announce,
        "managed" => Mode::Managed,
        _ => {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "The update mode must be announce or managed.",
            ));
        }
    };
    let name = body.name.trim();
    if !valid_name(name) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"detail":{
                "field":"name", "message":"Use 1 to 64 Latin letters (A–Z), digits, dots, hyphens or underscores for the name."
            }})),
        ));
    }
    let audit_ok = f.audit_ok.ok_or_else(unsupported)?;
    store.with_records(f, |records, now, _| {
        let live = records.values().filter(|r| r.state(now) == "live");
        if live.take(MAX_LIVE).count() == MAX_LIVE {
            let message = format!(
                "There are already {MAX_LIVE} unused enrollment tokens. Revoke one or wait for one to expire."
            );
            return Err(error(StatusCode::CONFLICT, &message));
        }
        let id = records.keys().next_back().copied().unwrap_or(0).checked_add(1).ok_or_else(invalid)?;
        let mut record = Record::new(id, name.to_owned(), mode, now).ok_or_else(invalid)?;
        record.revoked = !audit_ok;
        let row = records.entry(id).or_insert(record);
        if !audit_ok {
            return Err(error(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"));
        }
        Ok(Json(row.view(now)))
    })
}

fn probe_requested(query: &str) -> Result<bool, Error> {
    let value = form_urlencoded::parse(query.as_bytes())
        .filter(|(k, _)| k == "probe")
        .last();
    match value.map(|(_, v)| v.to_ascii_lowercase()).as_deref() {
        None | Some("0" | "off" | "f" | "false" | "n" | "no") => Ok(false),
        Some("1" | "on" | "t" | "true" | "y" | "yes") => Ok(true),
        _ => Err(invalid()),
    }
}

async fn detail(
    f: Observations,
    State(store): State<Store>,
    Path(id): Path<String>,
    uri: Uri,
) -> Reply {
    let id = id.parse::<i64>().map_err(|_| invalid())?;
    let probe = probe_requested(uri.query().unwrap_or_default())?;
    store.with_records(f, |records, now, workers| {
        let row = records.get(&id).ok_or_else(missing)?;
        let mut view = row.view(now);
        view["worker"] = match workers.iter().find(|w| Some(w.client_id) == row.client_id) {
            Some(w) if w.id > 0 => w.view(now, probe).ok_or_else(unsupported)?,
            Some(_) => return Err(invalid()),
            None => Value::Null,
        };
        Ok(Json(view))
    })
}

async fn revoke(f: Observations, State(store): State<Store>, Path(id): Path<String>) -> Reply {
    let id = id.parse::<i64>().map_err(|_| invalid())?;
    store.with_records(f, |records, _, _| {
        let row = records.get_mut(&id).ok_or_else(missing)?;
        if row.used_at.is_some() || row.revoked {
            return Err(error(
                StatusCode::CONFLICT,
                "This token has already been used or revoked. To undo an enrollment, remove the server on the fleet page.",
            ));
        }
        row.revoked = true;
        Ok(Json(json!({"status":"revoked"})))
    })
}
