//! The picture of a browser and the keys typed into it, for the server.
//!
//! The worker's key check runs in front of every route. This one also asks how the caller got
//! here: over the pinned link, or over plain HTTP from a container beside this one. Everything
//! else is refused, also with the right key, because whoever sits on the way could read
//! passwords as they are typed.

use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::{Json, Router};
use cashpilot_desktop_instances::InstanceId;
use cashpilot_desktop_stream_api::{DisplayIo, DisplayOpener, StreamError, worker_routes};
use cashpilot_docker_peer::is_container_on_our_network;
use cashpilot_worker_runtime::DockerError;
use serde_json::{Value, json};

use super::{Problem, find, is_active};
use crate::heartbeat::link::LinkPeer;
use crate::state::WorkerState;

/// `GET /api/desktops/{id}/stream`. The caller puts the key check in front.
pub(super) fn routes(state: Arc<WorkerState>) -> Router {
    let docker = state.clone();
    let beside_us = move |from: IpAddr| {
        let state = docker.clone();
        async move { is_container_on_our_network(from).await && docker_lists(&state, from).await }
    };
    guarded(worker_routes(Arc::new(Opener(state))), beside_us)
}

const DOCKER_WAIT: Duration = Duration::from_secs(5);

/// Whether Docker lists `peer` as a container on a bridge network that this worker is on too. An
/// overlay network reaches other machines, and a box on the LAN is not in the list. No answer
/// means no.
async fn docker_lists(state: &WorkerState, peer: IpAddr) -> bool {
    let look = async {
        for own in [state.hostname.as_str(), "cashpilot-worker"] {
            let Ok(own) = state.docker.inspect_container(own).await else {
                continue;
            };
            // With a hostname of its own choice, the second name can be another worker.
            if own.pointer("/Config/Hostname").and_then(Value::as_str) != Some(&state.hostname) {
                continue;
            }
            let networks = own.pointer("/NetworkSettings/Networks");
            for network in networks.and_then(Value::as_object)?.values() {
                let id = network.get("NetworkID").and_then(Value::as_str);
                let Some(id) = id.filter(|id| !id.is_empty()) else {
                    continue;
                };
                if let Ok(network) = state.docker.inspect_network(id).await
                    && is_local_bridge_with(&network, peer)
                {
                    return Some(());
                }
            }
            return None;
        }
        None
    };
    matches!(tokio::time::timeout(DOCKER_WAIT, look).await, Ok(Some(())))
}

fn is_local_bridge_with(network: &Value, peer: IpAddr) -> bool {
    let address = |container: &Value| {
        let text = container.get("IPv4Address")?.as_str()?;
        text.split('/').next()?.parse::<IpAddr>().ok()
    };
    network["Driver"] == "bridge"
        && network["Scope"] == "local"
        && network["Containers"].as_object().is_some_and(|all| {
            all.values()
                .any(|one| address(one) == Some(peer.to_canonical()))
        })
}

/// `beside_us` says whether an address is a container on one of this container's own networks.
fn guarded<N, F>(routes: Router, beside_us: N) -> Router
where
    N: Fn(IpAddr) -> F + Clone + Send + Sync + 'static,
    F: Future<Output = bool> + Send + 'static,
{
    routes.layer(middleware::from_fn(move |request: Request, next: Next| {
        let beside_us = beside_us.clone();
        async move {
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
        }
    }))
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
            .ok_or_else(|| StreamError::NotFound(format!("The browser {id} was not found")))?;
        if !is_active(&container) {
            return Err(not_running("The browser is not running"));
        }
        if let Some(Problem::Held(why)) = state.desktops.live(id, |live| live.problem.clone()) {
            return Err(StreamError::NotRunning(why.text));
        }
        let exec = state
            .docker
            .browser_viewer(id)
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

    use axum::Extension;
    use axum::http::Uri;
    use cashpilot_worker_runtime::{DockerClient, DockerEndpoint};
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex, split};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::{Error, Message};

    use super::*;
    use crate::state::WorkerAuthConfig;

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

    /// A worker whose Docker gives `answers`, and 404 for every other path.
    async fn beside_docker(answers: Value) -> WorkerState {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().fallback(async move |uri: Uri| {
            let path = uri.path();
            let path = path.find("/containers/").or(path.find("/networks/"));
            let path = path.map_or("", |at| &uri.path()[at..]);
            match answers.get(path) {
                Some(answer) => Json(answer.clone()).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        let auth = WorkerAuthConfig {
            worker_key: None,
            fleet_key: None,
            key_pending: false,
            worker_name: "box".to_owned(),
            worker_url: "http://127.0.0.1:1".to_owned(),
        };
        let host = "127.0.0.1".to_owned();
        let docker = DockerClient::new(DockerEndpoint::Tcp { host, port });
        let mut state = WorkerState::new(auth, docker);
        state.hostname = "4f1c".to_owned();
        state
    }

    #[tokio::test]
    async fn docker_must_list_the_neighbour_on_a_bridge_of_this_machine() {
        let worker = |hostname: &str| {
            json!({
                "Config": {"Hostname": hostname},
                "NetworkSettings": {"Networks": {"cashpilot-owned": {"NetworkID": "n1"}}},
            })
        };
        let network = |driver: &str, scope: &str| {
            json!({
                "Driver": driver,
                "Scope": scope,
                "Containers": {"c1": {"Name": "cashpilot-ui", "IPv4Address": "172.18.0.5/16"}},
            })
        };
        let bridge = network("bridge", "local");
        let (me, by_name) = ("/containers/4f1c/json", "/containers/cashpilot-worker/json");
        let server = "172.18.0.5";
        let all = |own: &str, hostname: &str, network: &Value| {
            let mut all = json!({"/networks/n1": network});
            all[own] = worker(hostname);
            all
        };
        for (answers, from, near, why) in [
            (all(me, "4f1c", &bridge), server, true, "the server"),
            (
                all(me, "4f1c", &bridge),
                "::ffff:172.18.0.5",
                true,
                "the same",
            ),
            (all(by_name, "4f1c", &bridge), server, true, "found by name"),
            (all(by_name, "77aa", &bridge), server, false, "not us"),
            (
                all(me, "4f1c", &bridge),
                "172.18.0.50",
                false,
                "not in the list",
            ),
            (
                all(me, "4f1c", &network("overlay", "swarm")),
                server,
                false,
                "other machines",
            ),
            (
                all(me, "4f1c", &network("macvlan", "local")),
                server,
                false,
                "the LAN",
            ),
            (
                all(me, "4f1c", &network("bridge", "swarm")),
                server,
                false,
                "not local",
            ),
            (
                json!({ me: worker("4f1c") }),
                server,
                false,
                "a hidden network",
            ),
            (json!({}), server, false, "a hidden worker"),
        ] {
            let state = beside_docker(answers).await;
            let found = docker_lists(&state, from.parse().unwrap()).await;
            assert_eq!(found, near, "{why}");
        }
    }
}
