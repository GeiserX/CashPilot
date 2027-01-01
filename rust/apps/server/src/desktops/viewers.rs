//! Closes the viewers of browser desktops when their login, account or worker goes.

use axum::extract::Request;
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use cashpilot_desktop_stream_api::Viewers;
use cashpilot_server_auth::{Principal, RequestBasePath, SessionManager};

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
