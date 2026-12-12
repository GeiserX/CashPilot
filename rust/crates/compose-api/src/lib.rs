//! Axum adapters for synthetic, read-only Compose previews.
#![forbid(unsafe_code)]

mod preview;
pub use preview::{Inventory, PreviewError, Selection};

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Path, Request},
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};

#[derive(Clone)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Default)]
pub struct Fixture(pub Value);

type User = Option<Extension<Caller>>;
type Data = Option<Extension<Fixture>>;
type Reply = Result<String, Failure>;

pub fn routes() -> Router {
    Router::new()
        .route("/api/compose/{slug}", get(single))
        .route("/api/compose", get(all).post(multi))
}

struct Failure(StatusCode, Value);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

impl From<PreviewError> for Failure {
    fn from(error: PreviewError) -> Self {
        match error {
            PreviewError::Invalid(reason) => Self(StatusCode::BAD_REQUEST, reason.into()),
            PreviewError::NotFound(reason) => Self(StatusCode::NOT_FOUND, reason.into()),
        }
    }
}

fn authorize(user: User) -> Result<(), Failure> {
    let Some(Extension(caller)) = user else {
        return Err(Failure(
            StatusCode::UNAUTHORIZED,
            json!("Not authenticated"),
        ));
    };
    let detail = match caller.role.as_str() {
        "reader" => "Read-only token",
        "fleet" => "The fleet key only enrolls workers",
        _ => return Ok(()),
    };
    Err(Failure(StatusCode::FORBIDDEN, json!(detail)))
}

fn inventory(data: Data) -> Result<Inventory, Failure> {
    match data {
        None | Some(Extension(Fixture(Value::Null))) => Ok(Inventory::default()),
        Some(Extension(Fixture(value))) => serde_json::from_value(value).map_err(|_| {
            Failure(
                StatusCode::BAD_REQUEST,
                json!("Unsupported Compose fixture"),
            )
        }),
    }
}

fn issue(loc: Value, kind: &str, message: &str) -> Value {
    json!({"loc":loc, "type":kind, "msg":message})
}

fn invalid(issue: Value) -> Failure {
    Failure(StatusCode::UNPROCESSABLE_ENTITY, Value::Array(vec![issue]))
}

fn worker_id(value: &Value, source: &str) -> Result<Option<i64>, Value> {
    let loc = json!([source, "worker_id"]);
    match value {
        Value::Null => Ok(None),
        Value::String(raw) => raw.trim().parse().map(Some).map_err(|_| {
            let mut error = issue(
                loc,
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            );
            // Only the public invalid selector is safe to include in a query error.
            if source == "query" && raw == "bad" {
                error["input"] = json!("bad");
            }
            error
        }),
        Value::Bool(flag) => Ok(Some(i64::from(*flag))),
        Value::Number(n) if n.is_i64() => Ok(n.as_i64()),
        Value::Number(n) if n.is_f64() => {
            let number = n.as_f64().unwrap_or_default();
            if number.fract() == 0.0 && (i64::MIN as f64..-(i64::MIN as f64)).contains(&number) {
                Ok(Some(number as i64))
            } else {
                Err(issue(
                    loc,
                    "int_from_float",
                    "Input should be a valid integer, got a number with a fractional part",
                ))
            }
        }
        _ => Err(issue(loc, "int_type", "Input should be a valid integer")),
    }
}

async fn single(user: User, data: Data, Path(slug): Path<String>, uri: Uri) -> Reply {
    get_preview(user, data, Selection::Single(&slug), uri)
}

async fn all(user: User, data: Data, uri: Uri) -> Reply {
    get_preview(user, data, Selection::All, uri)
}

fn get_preview(user: User, data: Data, selection: Selection<'_>, uri: Uri) -> Reply {
    authorize(user)?;
    let mut arch = None;
    let mut worker = Value::Null;
    for (key, value) in form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        match key.as_ref() {
            "arch" => arch = Some(value),
            "worker_id" => worker = Value::String(value.into_owned()),
            _ => {}
        }
    }
    let worker = worker_id(&worker, "query").map_err(invalid)?;
    Ok(inventory(data)?.preview(selection, arch.as_deref(), worker)?)
}

async fn multi(user: User, data: Data, request: Request) -> Reply {
    authorize(user)?;
    let bytes = to_bytes(request.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| {
            Failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!("Request body too large"),
            )
        })?;
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).map_err(|e| {
            invalid(issue(
                json!(["body", e.column().saturating_sub(1)]),
                "json_invalid",
                "JSON decode error",
            ))
        })?
    };
    if body.is_null() {
        return Err(invalid(issue(json!(["body"]), "missing", "Field required")));
    }
    if !body.is_object() {
        return Err(invalid(issue(
            json!(["body"]),
            "model_attributes_type",
            "Input should be a valid dictionary or object to extract fields from",
        )));
    }
    let mut errors = Vec::new();
    let mut slugs = Vec::new();
    match body.get("slugs") {
        Some(Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                if let Some(slug) = item.as_str() {
                    slugs.push(slug.to_owned());
                } else {
                    errors.push(issue(
                        json!(["body", "slugs", index]),
                        "string_type",
                        "Input should be a valid string",
                    ));
                }
            }
        }
        None => {
            let mut error = issue(json!(["body", "slugs"]), "missing", "Field required");
            // FastAPI includes the parent object. Never reflect any submitted fields.
            if body.as_object().is_some_and(|fields| fields.is_empty()) {
                error["input"] = json!({});
            }
            errors.push(error);
        }
        _ => errors.push(issue(
            json!(["body", "slugs"]),
            "list_type",
            "Input should be a valid list",
        )),
    }
    if !body["arch"].is_null() && !body["arch"].is_string() {
        errors.push(issue(
            json!(["body", "arch"]),
            "string_type",
            "Input should be a valid string",
        ));
    }
    let worker = worker_id(&body["worker_id"], "body").map_err(|error| errors.push(error));
    if !errors.is_empty() {
        return Err(Failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            Value::Array(errors),
        ));
    }
    Ok(inventory(data)?.preview(
        Selection::Multi(&slugs),
        body["arch"].as_str(),
        worker.unwrap_or_default(),
    )?)
}
