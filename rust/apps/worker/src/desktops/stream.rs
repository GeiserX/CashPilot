//! The picture of a browser and the keys typed into it, for the server.
//!
//! The worker's key check runs in front of every route. This one also asks how the caller got
//! here: over the pinned link, or over plain HTTP from a container beside this one. Everything
//! else is refused, also with the right key, because whoever sits on the way could read
//! passwords as they are typed.

use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use cashpilot_desktop_instances::InstanceId;
use cashpilot_desktop_stream_api::{DisplayIo, DisplayOpener, StreamError, worker_routes};
use cashpilot_docker_peer::is_container_on_our_network;
use cashpilot_socket_policy::BROWSER_VIEWER_COMMAND;
use cashpilot_worker_runtime::DockerError;
use serde_json::json;

use super::{Problem, find, is_active};
use crate::guards::id_of;
use crate::heartbeat::link::LinkPeer;
use crate::state::WorkerState;

/// `GET /api/desktops/{id}/stream`. The caller puts the key check in front.
pub(super) fn routes(state: Arc<WorkerState>) -> Router {
    guarded(
        worker_routes(Arc::new(Opener(state))),
        is_container_on_our_network,
    )
}

/// `beside_us` says whether an address is a container on one of this container's own networks.
fn guarded<F>(routes: Router, beside_us: fn(IpAddr) -> F) -> Router
where
    F: Future<Output = bool> + Send + 'static,
{
    routes.layer(middleware::from_fn(
        move |request: Request, next: Next| async move {
            let private = match request.extensions().get::<LinkPeer>().copied() {
                Some(LinkPeer::PinnedUi) => true,
                Some(LinkPeer::Plain(from)) => beside_us(from.ip()).await,
                Some(LinkPeer::TlsNoCert) | None => false,
            };
            if private {
                return next.run(request).await;
            }
            let detail = "A browser opens only over the pinned link to the server. Pair this \
                          worker on the Fleet page first";
            (StatusCode::FORBIDDEN, Json(json!({ "detail": detail }))).into_response()
        },
    ))
}

struct Opener(Arc<WorkerState>);

#[async_trait]
impl DisplayOpener for Opener {
    async fn open(&self, id: &InstanceId) -> Result<DisplayIo, StreamError> {
        let state = &self.0;
        let not_running = |why: &str| StreamError::NotRunning(why.to_owned());
        let container = find(state, id)
            .await
            .map_err(|err| StreamError::Unavailable(err.to_string()))?
            .ok_or_else(|| StreamError::NotFound(format!("The browser {id}")))?;
        if !is_active(&container) {
            return Err(not_running("The browser is not running"));
        }
        if let Some(Problem::Held(why)) = state.desktops.live(id, |live| live.problem.clone()) {
            return Err(StreamError::NotRunning(why));
        }
        let exec = state
            .docker
            .exec_stream(id_of(&container), BROWSER_VIEWER_COMMAND)
            .await
            .map_err(|err| match err {
                DockerError::NotFound(_) | DockerError::Api { status: 409, .. } => {
                    not_running("The browser just stopped")
                }
                other => StreamError::Unavailable(other.to_string()),
            })?;
        Ok(DisplayIo {
            output: Box::new(exec.output),
            input: Box::new(exec.input),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Mutex;
    use std::time::Duration;

    use axum::Extension;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex, split};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::{Error, Message};

    use super::*;

    const KEY: [u8; 8] = [4, 1, 0, 0, 0, 0, 0, 0x61];
    const SOON: Duration = Duration::from_secs(10);

    /// Keeps the container's end of every relay that was started.
    #[derive(Clone, Default)]
    struct Relays(Arc<Mutex<Vec<DuplexStream>>>);

    #[async_trait]
    impl DisplayOpener for Relays {
        async fn open(&self, _: &InstanceId) -> Result<DisplayIo, StreamError> {
            let (ours, theirs) = duplex(1 << 16);
            self.0.lock().unwrap().push(theirs);
            let (output, input) = split(ours);
            Ok(DisplayIo {
                output: Box::new(output),
                input: Box::new(input),
            })
        }
    }

    /// Opens the viewer as `peer`. With an answer, a picture and a key really crossed.
    async fn watch<F>(peer: Option<LinkPeer>, beside_us: fn(IpAddr) -> F) -> Result<(), u16>
    where
        F: Future<Output = bool> + Send + 'static,
    {
        let relays = Relays::default();
        let mut app = guarded(worker_routes(Arc::new(relays.clone())), beside_us);
        if let Some(peer) = peer {
            app = app.layer(Extension(peer));
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });

        let tcp = TcpStream::connect(host).await.unwrap();
        let url = format!("ws://{host}/api/desktops/default/stream");
        let mut page = match client_async(url, tcp).await {
            Ok((page, _)) => page,
            Err(Error::Http(answer)) => {
                assert!(relays.0.lock().unwrap().is_empty(), "a relay was started");
                return Err(answer.status().as_u16());
            }
            Err(err) => panic!("{err}"),
        };
        let mut container = relays.0.lock().unwrap().pop().unwrap();
        container.write_all(b"RFB 003.008\n").await.unwrap();
        let picture = timeout(SOON, page.next()).await.unwrap().unwrap().unwrap();
        assert_eq!(picture.into_data().as_ref(), b"RFB 003.008\n");

        page.send(Message::Binary(KEY.to_vec().into()))
            .await
            .unwrap();
        let mut got = Vec::new();
        timeout(SOON, async {
            while !got.ends_with(&KEY) {
                got.push(container.read_u8().await.unwrap());
            }
        })
        .await
        .unwrap();
        Ok(())
    }

    fn plain(from: &str) -> Option<LinkPeer> {
        Some(LinkPeer::Plain(SocketAddr::new(from.parse().unwrap(), 9)))
    }

    /// The container `172.18.0.5` and nobody else.
    async fn the_server(from: IpAddr) -> bool {
        from.to_string() == "172.18.0.5"
    }

    #[tokio::test]
    async fn a_picture_and_a_key_cross_the_pinned_link_and_the_network_of_one_compose_file() {
        assert_eq!(watch(Some(LinkPeer::PinnedUi), the_server).await, Ok(()));
        assert_eq!(watch(plain("172.18.0.5"), the_server).await, Ok(()));
    }

    #[tokio::test]
    async fn every_other_way_in_is_refused_before_a_relay_starts() {
        async fn anyone(_: IpAddr) -> bool {
            true
        }
        // It did not come through the worker's own listener, so nobody knows who it is.
        assert_eq!(watch(None, anyone).await, Err(403));
        assert_eq!(watch(Some(LinkPeer::TlsNoCert), anyone).await, Err(403));
        // The network's gateway, the LAN, and a neighbour that is not the server.
        for from in ["172.18.0.1", "192.168.1.20", "172.18.0.9"] {
            assert_eq!(watch(plain(from), the_server).await, Err(403), "{from}");
        }
        // The real check. No test runs as a container beside this address.
        let from = plain("192.0.2.7");
        assert_eq!(watch(from, is_container_on_our_network).await, Err(403));
    }
}
