//! Owner-only public storage metadata. No external operations.
#![forbid(unsafe_code)]

mod policy;
pub use policy::{Caller, DisplayPaths, Failure, Fixture, Operation, StorageStatus};

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::HttpBody,
    extract::{Request, State},
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};

type Shared = Arc<Mutex<StorageStatus>>;
type Reply = (StatusCode, Json<Value>);

/// One synthetic installation per router, shared by its clones.
pub fn routes() -> Router {
    Router::new()
        .route("/api/settings/encryption-key", get(status).head(disallowed))
        .route(
            "/api/settings/earner-secrets",
            get(earners).head(disallowed),
        )
        .route(
            "/api/settings/encryption-key/remove-data-copy",
            post(remove),
        )
        .method_not_allowed_fallback(disallowed)
        .with_state(Shared::default())
}

async fn disallowed() -> Reply {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail":"Method Not Allowed"})),
    )
}

async fn status(State(state): State<Shared>, request: Request) -> Reply {
    dispatch(state, request, Operation::Status)
}

async fn earners(State(state): State<Shared>, request: Request) -> Reply {
    dispatch(state, request, Operation::Earners)
}

async fn remove(State(state): State<Shared>, request: Request) -> Reply {
    dispatch(state, request, Operation::Remove)
}

fn dispatch(state: Shared, request: Request, op: Operation) -> Reply {
    let caller = request.extensions().get::<Caller>();
    // Never consume a body or derive an observation from client input.
    let fixture = if request.body().is_end_stream() && request.uri().query().is_none() {
        request.extensions().get::<Fixture>()
    } else {
        None
    };
    let paths = request.extensions().get::<DisplayPaths>();
    let result = state
        .lock()
        .map_err(|_| Failure::new(500, "Storage status unavailable"))
        .and_then(|mut state| state.decide_with_paths(op, caller, fixture, paths));
    match result {
        Ok(body) => (StatusCode::OK, Json(body)),
        Err(err) => (
            StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(json!({"detail":err.detail})),
        ),
    }
}
