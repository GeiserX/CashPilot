//! `GET /api/health` against the live worker runtime state (`app/worker_api.py:4156-4218`),
//! delegating response formatting to `cashpilot_health::Worker::report`.

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::get,
};
use cashpilot_health::Health;

use crate::state::WorkerState;

pub fn routes() -> Router<Arc<WorkerState>> {
    Router::new().route("/api/health", get(api_health))
}

async fn api_health(State(state): State<Arc<WorkerState>>) -> Response {
    let snapshot = state.health_snapshot();
    snapshot.report(Duration::ZERO).into_response()
}
