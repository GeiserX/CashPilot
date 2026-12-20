//! The one-time GitHub star prompt API (`app/routers/star_prompt.py`).
#![forbid(unsafe_code)]

use std::sync::Arc;

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use cashpilot_store_server::ServerStore;
use serde_json::{Value, json};

pub const STATE_KEY: &str = "star_prompt";
pub const ARMED: &str = "armed";
const DONE: [&str; 2] = ["clicked", "dismissed"];

/// Arm the star note after a confirmed payout, once per install.
/// Returns `true` if the note should show now; never fails the payout on DB error.
pub fn arm(store: &ServerStore) -> bool {
    let state = store.get_config(STATE_KEY).ok().flatten();
    if state.is_none() {
        let _ = store.with_connection(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO config (key, value) VALUES (?1, ?2)",
                rusqlite::params![STATE_KEY, ARMED],
            )
        });
        return store.get_config(STATE_KEY).ok().flatten().as_deref() == Some(ARMED);
    }
    state.as_deref() == Some(ARMED)
}

/// Mount `GET /api/star-prompt` and `POST /api/star-prompt` backed by `ServerStore`.
pub fn routes(store: Arc<ServerStore>) -> Router {
    Router::new()
        .route(
            "/api/star-prompt",
            get(get_star_prompt).post(post_star_prompt),
        )
        .with_state(store)
}

async fn get_star_prompt(State(store): State<Arc<ServerStore>>) -> Response {
    // A failed read is unknown state, not a hidden note: 3.x lets the error surface as a 500
    // (`app/routers/star_prompt.py:api_star_prompt`).
    match store.get_config(STATE_KEY) {
        Ok(state) => {
            let show = state.as_deref() == Some(ARMED);
            (StatusCode::OK, Json(json!({ "show": show }))).into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn post_star_prompt(State(store): State<Arc<ServerStore>>, body: Bytes) -> Response {
    let parsed: Option<Value> = serde_json::from_slice(&body).ok();
    let action = parsed
        .as_ref()
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("action"))
        .and_then(|v| v.as_str());
    let Some(action) = action.filter(|a| DONE.contains(a)) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "action must be clicked or dismissed" })),
        )
            .into_response();
    };
    if store.set_config(STATE_KEY, action).is_err() {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": "Failed to persist star prompt state" })),
        )
            .into_response();
    }
    (StatusCode::OK, Json(json!({ "show": false }))).into_response()
}
