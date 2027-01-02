use crate::{MAX_MESSAGE, SERVER_SILENCE, StreamError, refuse};
use async_trait::async_trait;
use axum::{
    Router,
    extract::{
        Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use cashpilot_desktop_instances::InstanceId;
use cashpilot_viewer_frames::{PING, PING_EVERY, encode};
use futures_util::{SinkExt, StreamExt};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};

/// The two ends of the `docker exec` of `BROWSER_VIEWER_COMMAND`, attached and without a TTY.
pub struct DisplayIo {
    /// The relay's stdout, with Docker's stream headers taken off.
    pub output: Box<dyn AsyncRead + Send + Unpin>,
    /// The relay's stdin. This crate writes the frames and the pings.
    pub input: Box<dyn AsyncWrite + Send + Unpin>,
}

#[async_trait]
pub trait DisplayOpener: Send + Sync {
    /// Starts one relay in the running browser `id`.
    async fn open(&self, id: &InstanceId) -> Result<DisplayIo, StreamError>;
}

/// `GET /api/desktops/{id}/stream`. The worker puts its own key check in front.
pub fn worker_routes(opener: Arc<dyn DisplayOpener>) -> Router {
    Router::new()
        .route("/api/desktops/{id}/stream", get(stream))
        .with_state(opener)
}

async fn stream(
    State(opener): State<Arc<dyn DisplayOpener>>,
    Path(id): Path<String>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Ok(id) = InstanceId::new(id) else {
        return refuse(StatusCode::BAD_REQUEST, "Not a browser id");
    };
    // Before the relay starts: a plain GET must not start one.
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(err) => return err.into_response(),
    };
    match opener.open(&id).await {
        Ok(io) => upgrade
            .max_message_size(MAX_MESSAGE)
            .on_upgrade(move |socket| relay(socket, io)),
        Err(err) => err.into_response(),
    }
}

async fn relay(socket: WebSocket, io: DisplayIo) {
    let DisplayIo {
        mut output,
        mut input,
    } = io;
    let (mut to_server, mut from_server) = socket.split();

    let picture = async {
        let mut chunk = vec![0; 32 * 1024];
        while let Ok(n @ 1..) = output.read(&mut chunk).await {
            let message = Message::Binary(chunk[..n].to_vec().into());
            if to_server.send(message).await.is_err() {
                break;
            }
        }
    };
    let keys = async {
        let mut ping = interval(PING_EVERY);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut silent_at = Instant::now() + SERVER_SILENCE;
        let mut frames = Vec::new();
        loop {
            frames.clear();
            tokio::select! {
                message = from_server.next() => {
                    silent_at = Instant::now() + SERVER_SILENCE;
                    match message {
                        Some(Ok(Message::Binary(bytes))) => encode(&bytes, &mut frames),
                        Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                        _ => break,
                    }
                }
                _ = ping.tick() => frames.extend_from_slice(&PING),
                () = sleep_until(silent_at) => break,
            }
            // A relay that takes nothing for this long is gone: its own limit is 15 s.
            let sent = timeout(SERVER_SILENCE, async {
                input.write_all(&frames).await?;
                input.flush().await
            });
            if !matches!(sent.await, Ok(Ok(()))) {
                break;
            }
        }
    };
    tokio::select! {
        () = picture => {}
        () = keys => {}
    }

    // The end of its input makes the relay exit. Read to the end, so Docker sees that too.
    let _ = timeout(Duration::from_secs(2), async {
        let _ = input.shutdown().await;
        let _ = tokio::io::copy(&mut output, &mut tokio::io::sink()).await;
    })
    .await;
    let _ = timeout(Duration::from_secs(1), to_server.close()).await;
}
