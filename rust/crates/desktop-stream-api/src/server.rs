use crate::{
    IDLE_LIMIT, MAX_MESSAGE, PAGE_SILENCE, RECHECK_EVERY, StreamError, refuse,
    viewers::{Full, Grant, Refused, TICKET_LIFE, Viewer, Viewers},
};
use async_trait::async_trait;
use axum::{
    Extension, Json, Router,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use cashpilot_desktop_instances::InstanceId;
use cashpilot_server_auth::{
    AuthMethod, Principal, RequestBasePath, Role, SessionManager, is_same_origin,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message as WorkerMessage, protocol},
};

trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// The WebSocket to a worker.
pub struct WorkerSocket(WebSocketStream<Box<dyn Io>>);

impl WorkerSocket {
    /// Takes any stream on which the worker already answered `101` to the upgrade. No byte
    /// after that answer may be lost: a stream that buffered some must give them first.
    pub async fn from_upgraded(
        stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    ) -> Self {
        let stream: Box<dyn Io> = Box::new(stream);
        Self(WebSocketStream::from_raw_socket(stream, protocol::Role::Client, None).await)
    }
}

#[async_trait]
pub trait WorkerConnector: Send + Sync {
    /// Would `connect` work now? It gives the same errors and opens nothing, so nobody who is
    /// watching notices. Somebody waits for it, so it must give up after a few seconds.
    async fn check(&self, worker_id: i64, id: &InstanceId) -> Result<(), StreamError>;

    /// Opens `GET /api/desktops/{id}/stream` on the worker, with the worker's own key.
    async fn connect(&self, worker_id: i64, id: &InstanceId) -> Result<WorkerSocket, StreamError>;

    /// What the page says when no more viewers may be open, in its language.
    fn full(&self, full: Full) -> String;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the login could not be checked")]
pub struct SessionCheckError;

#[async_trait]
pub trait SessionCheck: Send + Sync {
    /// Who the session cookie belongs to now, with the role they have now. `None` when it no
    /// longer works. An error closes the viewer, like `None`.
    async fn principal(&self, session_token: &str) -> Result<Option<Principal>, SessionCheckError>;
}

#[derive(Clone)]
struct Server {
    viewers: Viewers,
    workers: Arc<dyn WorkerConnector>,
    sessions: Arc<dyn SessionCheck>,
}

/// `POST /api/workers/{worker_id}/desktops/{id}/stream-ticket` and
/// `GET /api/workers/{worker_id}/desktops/{id}/stream?ticket=`.
pub fn server_routes(
    viewers: Viewers,
    workers: Arc<dyn WorkerConnector>,
    sessions: Arc<dyn SessionCheck>,
) -> Router {
    let base = "/api/workers/{worker_id}/desktops/{id}";
    Router::new()
        .route(&format!("{base}/stream-ticket"), post(ticket))
        .route(&format!("{base}/stream"), get(stream))
        .with_state(Server {
            viewers,
            workers,
            sessions,
        })
}

fn may_view(principal: &Principal) -> bool {
    principal.method == AuthMethod::Session && matches!(principal.role, Role::Owner | Role::Writer)
}

/// The caller's session cookie and what they ask to see. An API key never opens a viewer.
fn caller(
    principal: Option<Extension<Principal>>,
    base_path: Option<Extension<RequestBasePath>>,
    headers: &HeaderMap,
    worker_id: i64,
    id: String,
) -> Result<(String, Grant), Response> {
    let Some(Extension(principal)) = principal else {
        return Err(refuse(StatusCode::UNAUTHORIZED, "Not signed in"));
    };
    if !may_view(&principal) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "Your account cannot open a browser",
        ));
    }
    let base_path = base_path.map(|Extension(path)| path.0).unwrap_or_default();
    let token = SessionManager::extract_cookie_token(headers, &base_path)
        .ok_or_else(|| refuse(StatusCode::UNAUTHORIZED, "Not signed in"))?;
    let id =
        InstanceId::new(id).map_err(|_| refuse(StatusCode::BAD_REQUEST, "Not a browser id"))?;
    let grant = Grant::new(principal.uid, &token, worker_id, id);
    Ok((token, grant))
}

/// A WebSocket is outside the browser's same-origin rule, so the `Origin` must be there and
/// must be ours. `Sec-Fetch-Site` alone does not count: it says `none` for a typed address.
fn from_our_page(headers: &HeaderMap) -> bool {
    let mut headers = headers.clone();
    headers.remove("sec-fetch-site");
    headers.contains_key(header::ORIGIN) && is_same_origin(&headers)
}

async fn ticket(
    State(server): State<Server>,
    Path((worker_id, id)): Path<(i64, String)>,
    principal: Option<Extension<Principal>>,
    base_path: Option<Extension<RequestBasePath>>,
    headers: HeaderMap,
) -> Response {
    if !from_our_page(&headers) {
        return refuse(StatusCode::FORBIDDEN, "Not from this dashboard");
    }
    let (_, grant) = match caller(principal, base_path, &headers, worker_id, id) {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    // A page cannot read why a WebSocket was refused, so it learns it here. Only after the
    // rights: nobody else may find out which workers and browsers there are.
    if let Some(full) = server.viewers.full(&grant) {
        return StreamError::TooMany(server.workers.full(full)).into_response();
    }
    if let Err(err) = server.workers.check(worker_id, &grant.id).await {
        return err.into_response();
    }
    match server.viewers.mint(grant, std::time::Instant::now()) {
        Some(ticket) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({
                "ticket": ticket,
                "expires_in": TICKET_LIFE.as_secs(),
            })),
        )
            .into_response(),
        None => refuse(StatusCode::INTERNAL_SERVER_ERROR, "No random numbers"),
    }
}

#[derive(Deserialize)]
struct TicketQuery {
    #[serde(default)]
    ticket: String,
}

async fn stream(
    State(server): State<Server>,
    Path((worker_id, id)): Path<(i64, String)>,
    Query(query): Query<TicketQuery>,
    principal: Option<Extension<Principal>>,
    base_path: Option<Extension<RequestBasePath>>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if !from_our_page(&headers) {
        return refuse(StatusCode::FORBIDDEN, "Not from this dashboard");
    }
    let (token, grant) = match caller(principal, base_path, &headers, worker_id, id) {
        Ok(caller) => caller,
        Err(refusal) => return refusal,
    };
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(err) => return err.into_response(),
    };
    let now = std::time::Instant::now();
    let mut viewer = match server.viewers.redeem(&query.ticket, &grant, now) {
        Ok(viewer) => viewer,
        Err(Refused::Ticket) => return refuse(StatusCode::FORBIDDEN, "Open the browser again"),
        Err(Refused::Full(full)) => {
            return StreamError::TooMany(server.workers.full(full)).into_response();
        }
    };
    // The viewer already has its place, so a logout must not wait for a slow worker.
    let opened = tokio::select! {
        biased;
        () = viewer.closed() => return refuse(StatusCode::FORBIDDEN, "Open the browser again"),
        opened = server.workers.connect(worker_id, &grant.id) => opened,
    };
    let worker = match opened {
        Ok(worker) => worker,
        Err(err) => return err.into_response(),
    };
    upgrade
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |page| bridge(page, worker, viewer, server.sessions, token, grant.uid))
}

async fn bridge(
    page: WebSocket,
    worker: WorkerSocket,
    mut viewer: Viewer,
    sessions: Arc<dyn SessionCheck>,
    token: String,
    uid: i64,
) {
    let (mut to_page, mut from_page) = page.split();
    let (mut to_worker, mut from_worker) = worker.0.split();

    let picture = async {
        let mut ping = interval(RECHECK_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let message = tokio::select! {
                message = from_worker.next() => match message {
                    Some(Ok(WorkerMessage::Binary(bytes))) => Message::Binary(bytes),
                    Some(Ok(WorkerMessage::Ping(_) | WorkerMessage::Pong(_))) => continue,
                    _ => break,
                },
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            if to_page.send(message).await.is_err() {
                break;
            }
        }
    };
    let keys = async {
        let mut ping = interval(RECHECK_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut idle_at = Instant::now() + IDLE_LIMIT;
        // A browser answers every ping of ours, also for a tab in the background.
        let mut silent_at = Instant::now() + PAGE_SILENCE;
        loop {
            let message = tokio::select! {
                message = from_page.next() => {
                    silent_at = Instant::now() + PAGE_SILENCE;
                    match message {
                        Some(Ok(Message::Binary(bytes))) => {
                            if is_key_or_mouse(&bytes) {
                                idle_at = Instant::now() + IDLE_LIMIT;
                            }
                            WorkerMessage::Binary(bytes)
                        }
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                        _ => break,
                    }
                }
                _ = ping.tick() => WorkerMessage::Ping(Default::default()),
                () = sleep_until(idle_at) => break,
                () = sleep_until(silent_at) => break,
            };
            if to_worker.send(message).await.is_err() {
                break;
            }
        }
    };
    let signed_in = async {
        loop {
            tokio::time::sleep(RECHECK_EVERY).await;
            // No answer in time, an error and a changed role all end the viewer.
            let now = timeout(RECHECK_EVERY, sessions.principal(&token)).await;
            if !matches!(now, Ok(Ok(Some(who))) if who.uid == uid && may_view(&who)) {
                break;
            }
        }
    };
    // Any one of them ends the viewer. They are separate, so a page that stops reading cannot
    // hold up the login check.
    tokio::select! {
        () = picture => {}
        () = keys => {}
        () = signed_in => {}
        () = viewer.closed() => {}
    }
    // Its place is free now, and not after the good-byes below.
    drop(viewer);
    let _ = timeout(Duration::from_secs(1), async {
        let _ = to_worker.close().await;
        let _ = to_page.close().await;
    })
    .await;
}

/// The page asks for new pictures all the time, so only these count as somebody being there:
/// a key (4, or QEMU's 255/0) and the mouse (5).
fn is_key_or_mouse(message: &[u8]) -> bool {
    matches!(message, [4 | 5, ..] | [255, 0, ..])
}
