//! The picture of a browser desktop, from its container to the page.
//!
//! The page speaks WebSocket to the server, the server speaks WebSocket to the worker, and
//! the worker speaks to `cashpilot-vnc-stdio` inside the container through one `docker exec`.
//! No port is opened anywhere on the way.
#![forbid(unsafe_code)]

#[cfg(feature = "server")]
mod server;
#[cfg(feature = "server")]
mod viewers;
mod worker;

#[cfg(feature = "server")]
pub use server::{SessionCheck, SessionCheckError, WorkerConnector, WorkerSocket, server_routes};
#[cfg(feature = "server")]
pub use viewers::Viewers;
pub use worker::{DisplayIo, DisplayOpener, worker_routes};

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use std::time::Duration;

/// How often the server pings both of its sides and looks at the login again.
pub const RECHECK_EVERY: Duration = Duration::from_secs(5);
/// The worker closes a viewer whose server has gone silent this long.
pub const SERVER_SILENCE: Duration = Duration::from_secs(20);
/// Without a key press or a mouse move for this long, the viewer closes.
pub const IDLE_LIMIT: Duration = Duration::from_secs(15 * 60);
/// RFB messages from a page are small. A paste is the largest.
const MAX_MESSAGE: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    /// The whole sentence, like the others.
    #[error("{0}")]
    NotFound(String),
    /// The browser is not running, or it is held.
    #[error("{0}")]
    NotRunning(String),
    #[error("{0}")]
    Unavailable(String),
    /// This side failed, not the worker.
    #[error("{0}")]
    Internal(String),
}

impl IntoResponse for StreamError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::NotRunning(_) => StatusCode::CONFLICT,
            Self::Unavailable(_) => StatusCode::BAD_GATEWAY,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        refuse(status, &self.to_string())
    }
}

fn refuse(status: StatusCode, detail: &str) -> Response {
    (status, Json(serde_json::json!({ "detail": detail }))).into_response()
}
