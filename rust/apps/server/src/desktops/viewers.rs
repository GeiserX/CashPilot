//! Who may keep watching a browser.

use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::Request;
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use cashpilot_desktop_stream_api::{SessionCheck, SessionCheckError, Viewers};
use cashpilot_server_auth::{AuthState, Principal, RequestBasePath, SessionManager};
use cashpilot_store_server::ServerStore;
use rusqlite::OptionalExtension;

#[expect(
    dead_code,
    reason = "the stream route that uses it comes with the pinned link"
)]
pub(super) struct Logins {
    pub store: Arc<ServerStore>,
    pub auth: Arc<AuthState>,
}

#[async_trait]
impl SessionCheck for Logins {
    /// The cookie names the role of the day it was made. The database has today's, also after
    /// `cashpilot users` changed it from outside this process.
    async fn principal(&self, session_token: &str) -> Result<Option<Principal>, SessionCheckError> {
        let sessions = &self.auth.sessions;
        let Some(signed) = sessions.decode_token(session_token) else {
            return Ok(None);
        };
        let account: Option<(String, f64)> = self
            .store
            .with_connection(|db| {
                db.query_row(
                    "SELECT u.role,
                            MAX(COALESCE(u.password_changed_at, 0), COALESCE(r.revoked_before, 0))
                     FROM users u LEFT JOIN session_revocations r ON r.user_id = u.id
                     WHERE u.id = ?1",
                    [signed.uid],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
            })
            .map_err(|_| SessionCheckError)?;
        let Some((role, valid_from)) = account else {
            return Ok(None);
        };
        sessions.set_user_pwd_epoch(signed.uid, valid_from);
        Ok(sessions
            .decode_token(session_token)
            .filter(|now| now.role.as_str() == role))
    }
}

/// Closes viewers in the moment a login, an account or a worker goes. Without it they would
/// close at the next look at the login, up to five seconds later. It sits inside the login check.
pub async fn close_viewers(viewers: Viewers, request: Request, next: Next) -> Response {
    enum Ends {
        Session(String),
        User(i64),
        Worker(i64),
    }
    let path = request.uri().path().trim_end_matches('/').to_owned();
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let me = request.extensions().get::<Principal>().map(|p| p.uid);
    let ends = match (request.method(), parts.as_slice()) {
        (&Method::POST, ["logout"]) => {
            let prefix = request.extensions().get::<RequestBasePath>();
            let prefix = prefix.map(|p| p.0.as_str()).unwrap_or_default();
            SessionManager::extract_cookie_token(request.headers(), prefix).map(Ends::Session)
        }
        (&Method::POST, ["api", "users", "me", "password"]) => me.map(Ends::User),
        (&Method::POST, ["api", "users", id, "password"])
        | (&Method::PATCH | &Method::DELETE, ["api", "users", id]) => {
            id.parse().ok().map(Ends::User)
        }
        (&Method::DELETE, ["api", "workers", id]) => id.parse().ok().map(Ends::Worker),
        _ => None,
    };
    let response = next.run(request).await;
    let done = response.status().is_success() || response.status().is_redirection();
    match ends.filter(|_| done) {
        Some(Ends::Session(token)) => viewers.close_session(&token),
        Some(Ends::User(uid)) => viewers.close_user(uid),
        Some(Ends::Worker(worker_id)) => viewers.close_worker(worker_id),
        None => {}
    }
    response
}
