//! Tower-only adapter for synthetic, historical score records.
#![forbid(unsafe_code)]

pub mod history;

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use history::{History, Intents};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

type Store = Arc<Mutex<Intents>>;
type Error = (StatusCode, Json<Value>);

fn error(status: StatusCode, detail: impl Into<Value>) -> Error {
    let detail = detail.into();
    (status, Json(json!({"detail":detail})))
}

async fn access(request: Request, next: Next) -> Response {
    if request.method() == Method::HEAD {
        return wrong_method().await.into_response();
    }
    let Some(caller) = request.extensions().get::<Caller>() else {
        return error(StatusCode::UNAUTHORIZED, "Not authenticated").into_response();
    };
    let reason = match caller.role.as_str() {
        "reader" => "Read-only token",
        "fleet" => "The fleet key only enrolls workers",
        "owner" => return next.run(request).await,
        _ if request.method() == Method::GET && request.uri().path() == "/api/ip-scores" => {
            return next.run(request).await;
        }
        _ => "Owner access required",
    };
    error(StatusCode::FORBIDDEN, reason).into_response()
}

async fn wrong_method() -> Error {
    error(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
}

pub fn routes() -> Router {
    Router::new()
        .route("/api/ip-scores", get(scores))
        .route("/api/ip-scores/refresh", post(refresh))
        .route("/api/ip-checks", get(checks))
        .with_state(Store::default())
        .route_layer(middleware::from_fn(access))
        .method_not_allowed_fallback(wrong_method)
        .fallback(|| async { error(StatusCode::NOT_FOUND, "Not Found") })
}

fn input(fixture: Option<Extension<Fixture>>) -> Value {
    fixture
        .map(|Extension(Fixture(value))| value)
        .unwrap_or_default()
}

async fn scores(
    Extension(caller): Extension<Caller>,
    State(store): State<Store>,
    fixture: Option<Extension<Fixture>>,
) -> Json<Value> {
    let data = input(fixture);
    let history = History::new(&data);
    let intents = store.lock().expect("refresh intents");
    Json(history.scores(caller.role == "owner", &intents))
}

async fn checks(fixture: Option<Extension<Fixture>>) -> Json<Value> {
    Json(History::new(&input(fixture)).checks())
}

fn refresh_label(bytes: &[u8]) -> Result<String, Error> {
    let invalid = |loc: Value, kind: &str, msg: &str| {
        error(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!([{"loc":loc,"type":kind,"msg":msg}]),
        )
    };
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(bytes).map_err(|e| {
            let position = if e.is_eof() {
                bytes.len()
            } else {
                e.column().saturating_sub(1)
            };
            invalid(
                json!(["body", position]),
                "json_invalid",
                "JSON decode error",
            )
        })?
    };
    if body.is_null() {
        return Err(invalid(json!(["body"]), "missing", "Field required"));
    }
    if !body.is_object() {
        return Err(invalid(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        ));
    }
    match body.get("ip") {
        Some(Value::String(label)) => Ok(label.trim().to_owned()),
        Some(_) => Err(invalid(
            json!(["body", "ip"]),
            "string_type",
            "Input should be a valid string",
        )),
        // The reference includes an empty model when the required field is missing.
        // Never echo unknown properties from arbitrary input.
        None if body.as_object().is_some_and(|fields| fields.is_empty()) => Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!([{"loc":["body","ip"],"type":"missing","msg":"Field required","input":{}}]),
        )),
        None => Err(invalid(json!(["body", "ip"]), "missing", "Field required")),
    }
}

async fn refresh(
    State(store): State<Store>,
    fixture: Option<Extension<Fixture>>,
    body: Bytes,
) -> Result<Json<Value>, Error> {
    let label = refresh_label(&body)?;
    let data = input(fixture);
    let history = History::new(&data);
    let mut intents = store.lock().expect("refresh intents");
    history
        .refresh(&label, &mut intents)
        .map(Json)
        .ok_or_else(|| {
            error(
                StatusCode::NOT_FOUND,
                "That address is not an egress of this fleet",
            )
        })
}
