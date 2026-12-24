//! In-process GET views over a synthetic server database. No listener,
//! authentication, application startup, wall clock or alert dispatch.

mod domain;
mod store;

pub use domain::{HealthCounts, QuietVerdict, Reading, quiet_verdict};
pub use store::query_flatline_readings;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use axum::{
    Extension, Json, Router,
    extract::State,
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};

/// Trusted request extension supplied by the Tower caller. Absence denies access.
#[derive(Clone, Copy, Debug)]
pub enum Caller {
    Reader,
    Fleet,
    Viewer,
    Writer,
    Owner,
    Admin,
}

#[derive(Default)]
pub struct Context {
    pub names: BTreeMap<String, String>,
    pub quiet_days: BTreeMap<String, u32>,
}

struct App {
    db: Mutex<Connection>,
    context: Context,
    clock: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

#[derive(Clone, Copy)]
enum View {
    Scores,
    Flatlines,
}

/// Mount `/api/health/scores` and `/api/earnings/flatlines` against a real read-only SQLite connection.
pub fn router_with_connection(
    db: Connection,
    context: Context,
    clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    db.pragma_update(None, "query_only", true)?;
    let mut router = Router::new();
    for (path, view) in [
        ("/api/health/scores", View::Scores),
        ("/api/earnings/flatlines", View::Flatlines),
    ] {
        router = router
            .route(path, any(handle).layer(Extension(view)))
            .route(
                &format!("{path}/"),
                any(move |uri: Uri| async move {
                    let target = match uri.query() {
                        Some(query) => format!("{path}?{query}"),
                        None => path.to_owned(),
                    };
                    Redirect::temporary(&target)
                }),
            );
    }
    Ok(router.with_state(Arc::new(App {
        db: Mutex::new(db),
        context,
        clock: Box::new(clock),
    })))
}

/// Seed a disposable in-memory copy of the migrated schema once. Router
/// clones share the read-only fixture. Keep synchronous SQLite reads small.
pub fn demo_router(
    context: Context,
    clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    seed: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    let db = store::synthetic_db()?;
    seed(&db)?;
    router_with_connection(db, context, clock)
}

// FastAPI parses the scalar before the handler, but the range check runs
// after authorization. Zero represents any parsed integer outside 1..=90.
fn days(uri: &Uri) -> Result<u8, Value> {
    let Some((_, input)) = form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(key, _)| key == "days")
        .last()
    else {
        return Ok(7);
    };
    let value = input.trim();
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    let valid = whole
        .split('_')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        && !fraction.is_empty()
        && fraction.bytes().all(|b| b == b'0');
    let digits = whole.replace('_', "");
    if !valid || digits.len() > 4300 {
        let (kind, message) = if valid {
            (
                "int_parsing_size",
                "Unable to parse input string as an integer, exceeded maximum size",
            )
        } else {
            (
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            )
        };
        return Err(json!({"detail": [{
            "type": kind, "loc": ["query", "days"], "msg": message, "input": input
        }]}));
    }
    Ok(if value.starts_with('-') {
        0
    } else {
        digits.parse::<u8>().ok().filter(|&n| n <= 90).unwrap_or(0)
    })
}

fn error(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({"detail": detail}))).into_response()
}

async fn handle(
    State(app): State<Arc<App>>,
    Extension(view): Extension<View>,
    caller: Option<Extension<Caller>>,
    method: Method,
    uri: Uri,
) -> Response {
    if method != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail": "Method Not Allowed"})),
        )
            .into_response();
    }
    let window = match view {
        View::Scores => match days(&uri) {
            Ok(n) => Some(n),
            Err(body) => return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response(),
        },
        View::Flatlines => None,
    };
    match caller.map(|Extension(role)| role) {
        None => return error(StatusCode::UNAUTHORIZED, "Not authenticated"),
        Some(Caller::Fleet) => {
            return error(StatusCode::FORBIDDEN, "The fleet key only enrolls workers");
        }
        Some(Caller::Reader) if window.is_none() => {
            return error(StatusCode::FORBIDDEN, "Read-only token");
        }
        Some(Caller::Reader | Caller::Viewer | Caller::Writer | Caller::Owner | Caller::Admin) => {}
    }
    if window == Some(0) {
        return error(StatusCode::BAD_REQUEST, "days must be between 1 and 90");
    }

    let unavailable = || error(StatusCode::SERVICE_UNAVAILABLE, "Readings unavailable");
    let now = (app.clock)();
    let Ok(db) = app.db.lock() else {
        return unavailable();
    };
    let result = match window {
        Some(days) => {
            store::scores(&db, &app.context, now, days).map(|rows| Json(rows).into_response())
        }
        None => store::flatlines(&db, &app.context, now.date_naive())
            .map(|rows| Json(rows).into_response()),
    };
    result.unwrap_or_else(|_| unavailable())
}
