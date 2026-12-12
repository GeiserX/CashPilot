//! In-process synthetic audit and activity views. No capture, network or listener.
#![forbid(unsafe_code)]

mod records;
mod validation;
mod views;

pub use records::{Changes, Records};
pub use views::Period;

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use records::Refresh;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone)]
pub struct Fixture(pub Value);

/// Response extension for the fixture host. Nothing executes this intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefreshIntent {
    pub uid: i64,
}

const AUDIT: &str = "/api/audit";
const SUMMARY: &str = "/api/activity/summary";
const CONTAINER: &str = "/api/activity/container";
const SETTINGS: &str = "/api/activity/settings";
const DELETE: &str = "/api/activity/delete";
const REFRESH: &str = "/api/activity/asn/refresh";

/// Use one router per synthetic dataset. Clones share only its in-memory edits.
pub fn routes() -> Router {
    let mut router = Router::new();
    for path in [AUDIT, SUMMARY, CONTAINER, SETTINGS, DELETE, REFRESH] {
        router = router
            .route(path, any(handle))
            .route(&format!("{path}/"), any(redirect));
    }
    router.with_state(Arc::new(Mutex::new(Changes::default())))
}

async fn redirect(uri: Uri) -> Redirect {
    let mut target = uri.path().trim_end_matches('/').to_owned();
    if let Some(query) = uri.query() {
        target.push('?');
        target.push_str(query);
    }
    Redirect::temporary(&target)
}

struct Failure(StatusCode, Value);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}

fn owner(request: &Request) -> Result<i64, Failure> {
    let Some(caller) = request.extensions().get::<Caller>() else {
        return Err(Failure(
            StatusCode::UNAUTHORIZED,
            json!("Not authenticated"),
        ));
    };
    let detail = match caller.role.as_str() {
        "owner" => return Ok(caller.uid),
        "reader" => "Read-only token",
        "fleet" => "The fleet key only enrolls workers",
        _ => "Owner access required",
    };
    Err(Failure(StatusCode::FORBIDDEN, json!(detail)))
}

fn period(days: i64) -> Result<Period, Failure> {
    Period::from_days(days)
        .ok_or_else(|| Failure(StatusCode::BAD_REQUEST, json!("days must be 1, 7 or 30")))
}

fn refresh(records: Records, uid: i64) -> Result<Response, Failure> {
    if !records.asn.download_enabled {
        return Err(Failure(
            StatusCode::CONFLICT,
            json!("The download is disabled (CASHPILOT_ACTIVITY_ASN_URL is empty)."),
        ));
    }
    let mut response = match records.refresh {
        Refresh::Busy => Failure(
            StatusCode::CONFLICT,
            json!("A download is already running."),
        )
        .into_response(),
        Refresh::Failed => Failure(
            StatusCode::BAD_GATEWAY,
            json!("The network table could not be downloaded."),
        )
        .into_response(),
        Refresh::Ok => Json(records.asn).into_response(),
    };
    response.extensions_mut().insert(RefreshIntent { uid });
    Ok(response)
}

enum Action {
    Audit(i64),
    Summary(i64),
    Container(i64, String, i64),
    Settings(i64, bool),
    Delete(i64),
    Refresh,
}

async fn handle(
    State(state): State<Arc<Mutex<Changes>>>,
    mut request: Request,
) -> Result<Response, Failure> {
    let expected = match request.uri().path() {
        AUDIT | SUMMARY | CONTAINER => Method::GET,
        _ => Method::POST,
    };
    if request.method() != expected {
        return Ok((
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, expected.as_str())],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response());
    }

    // FastAPI validates query scalars before the inline owner check.
    let caller = owner(&request);
    if expected != Method::GET
        && let Err(error) = caller
    {
        return Err(error);
    }
    let fixture = request
        .extensions_mut()
        .remove::<Fixture>()
        .map(|f| f.0)
        .unwrap_or_else(|| json!({}));
    let action = validation::parse(request).await?;
    let uid = caller?;
    let mut records: Records = serde_json::from_value(fixture).map_err(|_| {
        Failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Invalid activity fixture"),
        )
    })?;
    let mut changes = state.lock().unwrap_or_else(|error| error.into_inner());
    changes.apply(&mut records);
    let result = match action {
        Action::Audit(limit) => Some(records.audit(limit)),
        Action::Summary(days) => Some(records.summary(period(days)?)),
        Action::Container(id, name, days) => {
            if name.is_empty() {
                return Err(Failure(
                    StatusCode::BAD_REQUEST,
                    json!("container is required"),
                ));
            }
            records.container(id, &name, period(days)?)
        }
        Action::Settings(id, enabled) => changes.settings(&records, id, enabled),
        Action::Delete(id) => changes.delete(&records, id),
        Action::Refresh => return refresh(records, uid),
    };
    result
        .map(|value| Json(value).into_response())
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, json!("Worker not found")))
}
