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
        // An unpaired worker's open viewers end with its connection. This burns the tickets too.
        (&Method::DELETE, ["api", "workers", id])
        | (&Method::POST, ["api", "workers", id, "unpair"]) => id.parse().ok().map(Ends::Worker),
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use axum::http::StatusCode;
    use axum::routing::{delete, post};
    use axum::{Extension, Router, middleware};
    use cashpilot_desktop_instances::InstanceId;
    use cashpilot_desktop_stream_api::{
        Full, SessionCheck, SessionCheckError, StreamError, WorkerConnector, WorkerSocket,
        server_routes,
    };
    use cashpilot_server_auth::{AuthMethod, Role};
    use serde_json::Value;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::{Error, client::IntoClientRequest};

    use super::*;

    /// A worker whose screen never sends anything.
    struct Worker;

    #[async_trait]
    impl WorkerConnector for Worker {
        async fn check(&self, _: i64, _: &InstanceId) -> Result<(), StreamError> {
            Ok(())
        }
        async fn connect(&self, _: i64, _: &InstanceId) -> Result<WorkerSocket, StreamError> {
            let (ours, theirs) = tokio::io::duplex(1 << 12);
            tokio::spawn(async move {
                let _open = theirs;
                std::future::pending::<()>().await;
            });
            Ok(WorkerSocket::from_upgraded(ours).await)
        }
        fn full(&self, _: Full) -> String {
            String::new()
        }
    }

    struct SignedIn;

    fn owner() -> Principal {
        Principal {
            uid: 1,
            username: "owner".into(),
            role: Role::Owner,
            method: AuthMethod::Session,
        }
    }

    #[async_trait]
    impl SessionCheck for SignedIn {
        async fn principal(&self, _: &str) -> Result<Option<Principal>, SessionCheckError> {
            Ok(Some(owner()))
        }
    }

    /// The status of a try to open a viewer on worker 7. `Err` with the server's answer.
    async fn open(host: &str, cookie: &str, ticket: &str) -> Result<(), u16> {
        let url = format!("ws://{host}/api/workers/7/desktops/default/stream?ticket={ticket}");
        let mut request = url.into_client_request().unwrap();
        let headers = request.headers_mut();
        headers.insert("cookie", cookie.parse().unwrap());
        headers.insert("origin", format!("http://{host}").parse().unwrap());
        let tcp = TcpStream::connect(host).await.unwrap();
        match client_async(request, tcp).await {
            Ok(_) => Ok(()),
            Err(Error::Http(answer)) => Err(answer.status().as_u16()),
            Err(err) => panic!("{err}"),
        }
    }

    #[tokio::test]
    async fn a_ticket_ends_with_the_worker_or_its_pairing_and_not_with_a_refusal() {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let viewers = Viewers::default();
        let app = server_routes(viewers.clone(), Arc::new(Worker), Arc::new(SignedIn))
            .route("/api/workers/7/unpair", post(async || StatusCode::OK))
            .route("/api/workers/8/unpair", post(async || StatusCode::OK))
            .route("/api/workers/7", delete(async || StatusCode::CONFLICT))
            .layer(middleware::from_fn(move |request, next| {
                close_viewers(viewers.clone(), request, next)
            }))
            .layer(Extension(owner()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, app).await });

        let http = reqwest::Client::new();
        let cookie = format!("{}=token", SessionManager::session_cookie_name(""));
        for (method, path, opens) in [
            // Another worker, and a removal that was refused.
            (Method::POST, "/api/workers/8/unpair", Ok(())),
            (Method::DELETE, "/api/workers/7", Ok(())),
            (Method::POST, "/api/workers/7/unpair", Err(403)),
        ] {
            let ticket: Value = http
                .post(format!(
                    "http://{host}/api/workers/7/desktops/default/stream-ticket"
                ))
                .header("origin", format!("http://{host}"))
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let ticket = ticket["ticket"].as_str().unwrap();
            let url = format!("http://{host}{path}");
            http.request(method, url).send().await.unwrap();
            assert_eq!(open(&host, &cookie, ticket).await, opens, "{path}");
        }
    }
}
