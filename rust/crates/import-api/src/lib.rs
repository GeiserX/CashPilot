//! Disposable synthetic observations. No file, worker or configuration backends.
#![forbid(unsafe_code)]

pub mod custom;
mod files;
pub mod imports;

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn pairs(value: &Value) -> impl Iterator<Item = (&str, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.as_str(), v))
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

#[derive(Debug)]
pub struct Error {
    pub status: u16,
    pub detail: Value,
}

impl Error {
    fn new(status: u16, detail: impl Into<Value>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }

    fn bad(detail: impl Into<Value>) -> Self {
        Self::new(400, detail)
    }

    // Never put the request body or file contents into validation errors.
    fn model(loc: Value, kind: &str, message: &str) -> Self {
        Self::new(422, json!([{"loc":loc,"type":kind,"msg":message}]))
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(json!({"detail":self.detail}))).into_response()
    }
}

#[derive(Default)]
struct Scratch {
    custom: custom::Services,
    imports: imports::Drafts,
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    List,
    Create,
    Edit,
    Remove,
    Preview,
    Apply,
    Drafts,
    Forget,
    Deploy,
}

pub fn routes() -> Router {
    Router::new()
        .route(
            "/api/custom-services",
            get(handle)
                .layer(Extension(Op::List))
                .merge(post(handle).layer(Extension(Op::Create))),
        )
        .route(
            "/api/custom-services/{slug}",
            put(handle)
                .layer(Extension(Op::Edit))
                .merge(delete(handle).layer(Extension(Op::Remove))),
        )
        .route(
            "/api/import/preview",
            post(handle).layer(Extension(Op::Preview)),
        )
        .route(
            "/api/import/apply",
            post(handle).layer(Extension(Op::Apply)),
        )
        .route(
            "/api/import/drafts",
            get(handle).layer(Extension(Op::Drafts)),
        )
        .route(
            "/api/import/drafts/{slug}",
            delete(handle).layer(Extension(Op::Forget)),
        )
        .route(
            "/api/import/drafts/{slug}/deploy",
            post(handle).layer(Extension(Op::Deploy)),
        )
        .with_state(Arc::new(Mutex::new(Scratch::default())))
}

async fn handle(
    State(store): State<Arc<Mutex<Scratch>>>,
    Extension(op): Extension<Op>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    Path(params): Path<HashMap<String, String>>,
    req: Request,
) -> Result<Response, Error> {
    let Some(Extension(caller)) = caller else {
        return Err(Error::new(401, "Not authenticated"));
    };
    match caller.role.as_str() {
        "reader" => return Err(Error::new(403, "Read-only token")),
        "fleet" => return Err(Error::new(403, "The fleet key only enrolls workers")),
        "owner" => (),
        _ if op == Op::List => (),
        _ => return Err(Error::new(403, "Owner access required")),
    }
    let fixture = fixture
        .map(|Extension(Fixture(value))| value)
        .unwrap_or_default();
    let slug = params.get("slug").map_or("", String::as_str);
    let worker_id = if op == Op::Deploy {
        let invalid = |worker_id: Option<&str>| {
            // Only the public worker selector belongs in this error.
            Error::new(
                422,
                json!([{
                    "loc":["query","worker_id"],
                    "type":"int_parsing",
                    "msg":"Input should be a valid integer, unable to parse string as an integer",
                    "input":worker_id,
                }]),
            )
        };
        let Query(query) =
            Query::<HashMap<String, String>>::try_from_uri(req.uri()).map_err(|_| invalid(None))?;
        query
            .get("worker_id")
            .map(|id| id.trim().parse::<i64>().map_err(|_| invalid(Some(id))))
            .transpose()?
    } else {
        None
    };
    let manual = matches!(op, Op::Apply | Op::Preview);
    let body = if manual || matches!(op, Op::Deploy | Op::Create | Op::Edit) {
        let limit = if manual { 256 * 1024 } else { 2 * 1024 * 1024 };
        let bytes = to_bytes(req.into_body(), limit).await.map_err(|_| {
            Error::new(
                413,
                if manual {
                    "The upload is larger than 256 KiB."
                } else {
                    "Request body too large"
                },
            )
        })?;
        if bytes.is_empty() && op == Op::Deploy {
            Value::Null
        } else if manual {
            serde_json::from_slice::<Value>(&bytes)
                .ok()
                .filter(Value::is_object)
                .ok_or_else(|| Error::bad("Expected a JSON object."))?
        } else {
            serde_json::from_slice(&bytes)
                .map_err(|_| Error::model(json!(["body"]), "json_invalid", "JSON decode error"))?
        }
    } else {
        Value::Null
    };
    let mut db = store
        .lock()
        .map_err(|_| Error::new(500, "Scratch state unavailable"))?;
    let reply = match op {
        Op::List => db.custom.list(&fixture, caller.role == "owner"),
        Op::Create => db.custom.save(&fixture, None, &body)?,
        Op::Edit => db.custom.save(&fixture, Some(slug), &body)?,
        Op::Remove => db.custom.delete(&fixture, slug)?,
        Op::Preview => db.imports.preview(&fixture, &body)?,
        Op::Apply => db.imports.apply(&fixture, &body)?,
        Op::Drafts => db.imports.list(&fixture),
        Op::Forget => db.imports.forget(&fixture, slug)?,
        Op::Deploy => db.imports.preflight(&fixture, slug, worker_id, &body)?,
    };
    let mut response = Json(reply).into_response();
    if op == Op::Deploy {
        response
            .headers_mut()
            .insert("x-cashpilot-dry-run", HeaderValue::from_static("true"));
    }
    Ok(response)
}
