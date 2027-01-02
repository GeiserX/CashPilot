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
pub use viewers::{Full, Viewers};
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
/// The server closes a viewer whose page has not answered its pings this long, for example on a
/// phone that lost its network. Longer than the worker's, for a slow line with a large picture.
pub const PAGE_SILENCE: Duration = Duration::from_secs(30);
/// Open viewers of one browser. Each is a process in its container. The server counts them, and
/// the worker counts again for itself.
pub const MAX_OPEN_PER_BROWSER: usize = 3;
/// Open viewers of one person, over all browsers of the server.
pub const MAX_OPEN_PER_USER: usize = 8;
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
    /// As many viewers are open as may be.
    #[error("{0}")]
    TooMany(String),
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
            Self::TooMany(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Unavailable(_) => StatusCode::BAD_GATEWAY,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        refuse(status, &self.to_string())
    }
}

fn refuse(status: StatusCode, detail: &str) -> Response {
    (status, Json(serde_json::json!({ "detail": detail }))).into_response()
}
