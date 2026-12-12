//! Offline server views over synthetic worker observations. Tower replay only.
#![forbid(unsafe_code)]

pub mod layers;
mod reports;

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Path, Request, State},
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use layers::{Choices, Worker};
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

type Store = Arc<Mutex<HashMap<String, Choices>>>;
type Reply = (StatusCode, Json<Value>);

fn error(status: StatusCode, detail: impl Into<Value>) -> Reply {
    let detail = detail.into();
    (status, Json(json!({"detail":detail})))
}

fn missing_worker() -> Reply {
    error(StatusCode::NOT_FOUND, "Worker not found")
}

async fn access(request: Request, next: Next) -> Response {
    if request.method() == Method::HEAD {
        return method_not_allowed().await.into_response();
    }
    let Some(caller) = request.extensions().get::<Caller>() else {
        return error(StatusCode::UNAUTHORIZED, "Not authenticated").into_response();
    };
    let owner_only = request.method() == Method::POST;
    let reason = match caller.role.as_str() {
        "fleet" => "The fleet key only enrolls workers",
        "reader" if owner_only => "Read-only token",
        "owner" => return next.run(request).await,
        _ if owner_only => "Owner access required",
        _ => return next.run(request).await,
    };
    error(StatusCode::FORBIDDEN, reason).into_response()
}

async fn method_not_allowed() -> Reply {
    error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
}

/// Each router owns an independent in-memory set of saved choices.
pub fn routes() -> Router {
    Router::new()
        .route("/api/layers", get(list))
        .route("/api/workers/{worker_id}/runtime-choice", post(choose))
        .with_state(Store::default())
        .merge(reports::routes())
        .route_layer(middleware::from_fn(access))
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(|| async { error(StatusCode::NOT_FOUND, "Not Found") })
}

fn worker_id(raw: &str) -> Result<i64, Reply> {
    raw.trim().parse().map_err(|_| {
        error(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!([{
                "loc":["path","worker_id"], "type":"int_parsing",
                "msg":"Input should be a valid integer, unable to parse string as an integer"
            }]),
        )
    })
}

fn workers(input: &Value) -> impl Iterator<Item = &Value> {
    input["workers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| w["id"].is_i64())
}

async fn list(State(store): State<Store>, fixture: Option<Extension<Fixture>>) -> Json<Value> {
    let Fixture(input) = fixture.map(|Extension(f)| f).unwrap_or_default();
    let saved = store.lock().expect("choice store");
    let mut views = json!({});
    for row in workers(&input) {
        let worker = Worker::new(row, &input);
        if worker.eligible() {
            let choices = saved
                .get(&worker.key())
                .cloned()
                .unwrap_or_else(|| worker.seed());
            views[row["id"].to_string()] = worker.view(&choices);
        }
    }
    Json(json!({"workers":views,"commands":{"error":
        "This CashPilot UI is a development build, so it cannot pin the command to a release. Run a released image to get it."
    }}))
}

fn request_body(bytes: &[u8]) -> Result<Value, Reply> {
    let invalid = |detail| error(StatusCode::UNPROCESSABLE_ENTITY, detail);
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(bytes).map_err(|err| {
            let position = if err.is_eof() {
                bytes.len()
            } else {
                err.column().saturating_sub(1)
            };
            invalid(
                json!([{"loc":["body",position],"type":"json_invalid","msg":"JSON decode error"}]),
            )
        })?
    };
    if body.is_null() {
        return Err(invalid(
            json!([{"loc":["body"],"type":"missing","msg":"Field required"}]),
        ));
    }
    if !body.is_object() {
        return Err(invalid(
            json!([{"loc":["body"],"type":"model_attributes_type",
            "msg":"Input should be a valid dictionary or object to extract fields from"}]),
        ));
    }
    let mut errors = Vec::new();
    for field in ["slug", "choice"] {
        if field == "choice" && body.get(field).is_none() {
            errors.push(json!({"loc":["body",field],"type":"missing","msg":"Field required"}));
        } else if !body[field].is_null() && !body[field].is_string() {
            errors.push(json!({"loc":["body",field],"type":"string_type","msg":"Input should be a valid string"}));
        }
    }
    if errors.is_empty() {
        Ok(body)
    } else {
        Err(invalid(Value::Array(errors)))
    }
}

async fn choose(
    State(store): State<Store>,
    Path(raw): Path<String>,
    fixture: Option<Extension<Fixture>>,
    bytes: Bytes,
) -> Result<Json<Value>, Reply> {
    let id = worker_id(&raw)?;
    let body = request_body(&bytes)?;
    let choice = body["choice"].as_str();
    if !matches!(choice, None | Some("runc" | "gvisor")) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "choice takes one of runc, gvisor, or null",
        ));
    }
    let Fixture(input) = fixture.map(|Extension(f)| f).unwrap_or_default();
    let worker = workers(&input)
        .filter(|row| row["id"] == id)
        .map(|row| Worker::new(row, &input))
        .find(Worker::eligible)
        .ok_or_else(missing_worker)?;
    let slug = body["slug"].as_str();
    if let Some(slug) = slug
        && !worker.known_service(slug)
    {
        return Err(error(
            StatusCode::NOT_FOUND,
            format!("Service '{slug}' not found"),
        ));
    }
    if let Some(choice) = choice
        && let Some(why) = worker.locked(slug.unwrap_or_default(), choice)
    {
        return Err(error(StatusCode::CONFLICT, why));
    }
    let mut saved = store.lock().expect("choice store");
    let choices = saved.entry(worker.key()).or_insert_with(|| worker.seed());
    worker.save(choices, slug, choice);
    Ok(Json(worker.view(choices)))
}
