//! In-process preferences and mode routes for migrated synthetic server fixtures.

mod store;
mod validation;

pub use store::{Preferences, PreferencesUpdate, Store};

use std::sync::{Arc, Mutex};

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use rusqlite::Connection;
use serde_json::{Value, json};

const PREFERENCES: &str = "/api/preferences";
const MODE: &str = "/api/mode";

/// Only the trusted fixture host supplies this request extension.
#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

/// Test observer on a successful POST response. Never serialized or scheduled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CollectionIntent {
    pub uid: i64,
}

/// Takes one idle, migrated synthetic connection. Router clones share it.
/// Small synchronous SQLite calls run inline, after any request body await.
pub fn routes(connection: Connection) -> Router {
    Router::new()
        .route(PREFERENCES, any(handle))
        .route(MODE, any(handle))
        .route("/api/preferences/", any(redirect))
        .route("/api/mode/", any(redirect))
        .with_state(Arc::new(Mutex::new(connection)))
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

impl Failure {
    fn bad_request(detail: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, Value::String(detail.into()))
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

async fn handle(
    State(db): State<Arc<Mutex<Connection>>>,
    caller: Option<Extension<Caller>>,
    request: Request,
) -> Result<Response, Failure> {
    let mode = request.uri().path() == MODE;
    let save = !mode && request.method() == Method::POST;
    if request.method() != Method::GET && !save {
        // FastAPI reports the first path match's method, including for HEAD.
        return Ok((
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response());
    }

    let Some(Extension(caller)) = caller else {
        return Err(Failure(
            StatusCode::UNAUTHORIZED,
            json!("Not authenticated"),
        ));
    };
    match caller.role.as_str() {
        "reader" => return Err(Failure(StatusCode::FORBIDDEN, json!("Read-only token"))),
        "fleet" => {
            return Err(Failure(
                StatusCode::FORBIDDEN,
                json!("The fleet key only enrolls workers"),
            ));
        }
        _ => {}
    }
    if mode {
        return Ok(Json(json!({"docker":false, "mode":"ui"})).into_response());
    }

    let input = if save {
        let (parts, body) = request.into_parts();
        // The size the server's other JSON routes accept (axum's default).
        let bytes = to_bytes(body, 2 * 1024 * 1024)
            .await
            .map_err(|_| Failure::bad_request("There was an error parsing the body"))?;
        Some(validation::body(&parts.headers, &bytes)?)
    } else {
        None
    };
    let patch = input.as_ref().map(validation::update).transpose()?;
    if patch.is_some() && caller.uid == 0 {
        return Err(Failure::bad_request(
            "API-key sessions have no preferences to save",
        ));
    }

    let result = {
        let db = db.lock().unwrap_or_else(|err| err.into_inner());
        respond(&Store::new(&db), &caller, patch)
    };
    Ok(result.unwrap_or_else(|_| {
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
    }))
}

fn respond(
    store: &Store<'_>,
    caller: &Caller,
    patch: Option<PreferencesUpdate<'_>>,
) -> rusqlite::Result<Response> {
    let uid = caller.uid;
    let Some(patch) = patch else {
        return Ok(match store.get(uid)? {
            Some(row) => Json(row).into_response(),
            None => Json(json!({
                "setup_mode": "fresh",
                "selected_categories": "[]",
                "timezone": "UTC",
                "setup_completed": false,
                "theme": null,
                "language": null,
            }))
            .into_response(),
        });
    };
    store.save(uid, &patch)?;
    let mut response = Json(json!({"status":"saved"})).into_response();
    // The posted flag controls every save, even when the row was already complete.
    if patch.setup_completed == Some(true) && matches!(caller.role.as_str(), "owner" | "writer") {
        response.extensions_mut().insert(CollectionIntent { uid });
    }
    Ok(response)
}
