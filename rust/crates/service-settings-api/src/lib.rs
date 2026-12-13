//! In-process replay of public service settings. Only the host supplies caller and fixture.
mod health;
mod rules;

pub use health::{Field, HealthRow, Observation, Service, Status};
pub use rules::{
    ConfigUpdate, MaskedConfig, Outcome, Preferences, RuleError, Seed, Settings, Tariff,
};

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone)]
pub struct Fixture(pub Value);

type Shared = Arc<Mutex<Option<Settings>>>;

const CONFIG: &str = "/api/config";
const HEALTH: &str = "/api/credentials/health";

pub fn routes() -> Router {
    Router::new()
        .route(CONFIG, any(config))
        .route("/api/config/{slug}", any(clear))
        .route(HEALTH, any(health))
        .with_state(Shared::default())
}

struct Failure(StatusCode, &'static str);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

impl From<RuleError> for Failure {
    fn from(error: RuleError) -> Self {
        let status = match error {
            RuleError::UnknownService => StatusCode::NOT_FOUND,
            _ => StatusCode::BAD_REQUEST,
        };
        Self(status, error.detail())
    }
}

fn guard(caller: Option<Extension<Caller>>, owner: bool) -> Result<(), Failure> {
    let Some(Extension(caller)) = caller else {
        return Err(Failure(StatusCode::UNAUTHORIZED, "Not authenticated"));
    };
    let reason = match caller.role.as_str() {
        "reader" => "Read-only token",
        "fleet" => "The fleet key only enrolls workers",
        "owner" => return Ok(()),
        _ if owner => "Owner access required",
        _ => return Ok(()),
    };
    Err(Failure(StatusCode::FORBIDDEN, reason))
}

fn replay(
    shared: Shared,
    fixture: Option<Extension<Fixture>>,
    action: impl FnOnce(&mut Settings) -> Result<Response, RuleError>,
) -> Result<Response, Failure> {
    let mut state = shared
        .lock()
        .map_err(|_| Failure(StatusCode::INTERNAL_SERVER_ERROR, "Settings unavailable"))?;
    let settings = match state.as_mut() {
        Some(settings) => settings,
        None => {
            let seed = match fixture {
                Some(Extension(Fixture(value @ Value::Object(_)))) => serde_json::from_value(value)
                    .map_err(|_| {
                        Failure(StatusCode::BAD_REQUEST, "Unsupported settings fixture")
                    })?,
                Some(_) => {
                    return Err(Failure(
                        StatusCode::BAD_REQUEST,
                        "Unsupported settings fixture",
                    ));
                }
                None => Seed::default(),
            };
            state.insert(Settings::new(seed)?)
        }
    };
    Ok(action(settings)?)
}

fn method_denied(allow: &'static str) -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, allow)],
        Json(json!({"detail":"Method Not Allowed"})),
    )
        .into_response()
}

async fn config(
    State(shared): State<Shared>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    request: Request,
) -> Result<Response, Failure> {
    let write = request.method() == Method::POST;
    if !write && request.method() != Method::GET {
        return Ok(method_denied("GET, POST"));
    }
    guard(caller, true)?;
    if !write {
        return replay(shared, fixture, |s| Ok(Json(s.masked()).into_response()));
    }
    let bytes = to_bytes(request.into_body(), 1024 * 1024)
        .await
        .map_err(|_| Failure(StatusCode::PAYLOAD_TOO_LARGE, "Request body too large"))?;
    // Never echo unrecognized field names, request input or serde diagnostics.
    let update = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|body| {
            body.is_object()
                && (body["expected_tariff"].is_null() || body["expected_tariff"].is_object())
        })
        .and_then(|body| serde_json::from_value::<ConfigUpdate>(body).ok());
    let Some(update) = update else {
        let detail = json!([{
            "type": "value_error", "loc": ["body"], "msg": "Invalid configuration update"
        }]);
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": detail})),
        )
            .into_response());
    };
    replay(shared, fixture, |s| {
        Ok(Json(s.save(update)?).into_response())
    })
}

async fn clear(
    State(shared): State<Shared>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    method: Method,
    Path(slug): Path<String>,
) -> Result<Response, Failure> {
    if method != Method::DELETE {
        return Ok(method_denied("DELETE"));
    }
    guard(caller, true)?;
    replay(shared, fixture, |s| {
        Ok(Json(s.clear(&slug)?).into_response())
    })
}

async fn health(
    State(shared): State<Shared>,
    caller: Option<Extension<Caller>>,
    fixture: Option<Extension<Fixture>>,
    method: Method,
) -> Result<Response, Failure> {
    if method != Method::GET {
        return Ok(method_denied("GET"));
    }
    guard(caller, false)?;
    replay(shared, fixture, |s| Ok(Json(s.health()).into_response()))
}
