//! The picture of a browser and the keys typed into it, for the server.
//!
//! The worker's key check runs in front of every route. This one also asks how the caller got
//! here: over the pinned link, or over plain HTTP from a container beside this one. Everything
//! else is refused, also with the right key, because whoever sits on the way could read
//! passwords as they are typed.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::{Json, Router};
use cashpilot_desktop_instances::InstanceId;
use cashpilot_desktop_stream_api::{DisplayIo, DisplayOpener, StreamError, worker_routes};
use cashpilot_docker_peer::{in_time, is_container_on_our_network};
use cashpilot_worker_runtime::DockerError;
use ipnet::Ipv4Net;
use serde_json::{Value, json};

use super::{Problem, find, is_active};
use crate::heartbeat::link::LinkPeer;
use crate::state::WorkerState;

/// `GET /api/desktops/{id}/stream`. The caller puts the key check in front.
pub(super) fn routes(state: Arc<WorkerState>) -> Router {
    let docker = state.clone();
    let beside_us = move |from: IpAddr| {
        let state = docker.clone();
        async move {
            is_container_on_our_network(from).await
                && in_time(on_a_local_bridge(&state, from)).await
        }
    };
    guarded(worker_routes(Arc::new(Opener(state))), beside_us)
}

/// Whether Docker says that the worker's network around `peer` is a bridge inside this machine.
///
/// The socket proxy leaves every container without our label out of the list, also the server.
/// So this asks for the network and not for the peer. Anything unclear means no.
async fn on_a_local_bridge(state: &WorkerState, peer: IpAddr) -> bool {
    let IpAddr::V4(peer) = peer.to_canonical() else {
        return false;
    };
    let Some(own) = own_container(state).await else {
        return false;
    };
    let networks = own.pointer("/NetworkSettings/Networks");
    let Some(networks) = networks.and_then(Value::as_object) else {
        return false;
    };
    let mut found = false;
    for network in networks.values() {
        let Some(subnet) = subnet_of(network) else {
            return false;
        };
        if !subnet.contains(&peer) {
            continue;
        }
        let id = network["NetworkID"].as_str().unwrap_or_default();
        match state.docker.inspect_network(id).await {
            Ok(all) if !id.is_empty() && is_inside(&all) && !is_gateway(peer, network, &all) => {
                found = true;
            }
            _ => return false,
        }
    }
    found
}

async fn own_container(state: &WorkerState) -> Option<Value> {
    for name in [state.hostname.as_str(), "cashpilot-worker"] {
        if let Ok(found) = state.docker.inspect_container(name).await
            // With a hostname of its own choice, the second name can be another worker.
            && found.pointer("/Config/Hostname")?.as_str()? == state.hostname
        {
            return Some(found);
        }
    }
    None
}

/// The subnet of this worker's own address in `network`.
fn subnet_of(network: &Value) -> Option<Ipv4Net> {
    let address = network["IPAddress"].as_str()?.parse().ok()?;
    let bits = u8::try_from(network["IPPrefixLen"].as_u64()?).ok()?;
    Ipv4Net::new(address, bits).ok().filter(|_| bits > 0)
}

/// The option names a bridge of the host, which can have a real network card as a port.
fn is_inside(network: &Value) -> bool {
    network["Driver"] == "bridge"
        && network["Scope"] == "local"
        && network["Options"]
            .as_object()
            .is_some_and(|options| !options.contains_key("com.docker.network.bridge.name"))
}

/// A gateway stands for whoever came in through a published port. Without an IPv4 one in the
/// answer, every address may be it.
fn is_gateway(peer: Ipv4Addr, network: &Value, all: &Value) -> bool {
    let configs = all.pointer("/IPAM/Config").and_then(Value::as_array);
    let gateways: Vec<Ipv4Addr> = configs
        .into_iter()
        .flatten()
        .chain([network])
        .filter_map(|from| from["Gateway"].as_str()?.parse().ok())
        .collect();
    gateways.is_empty() || gateways.contains(&peer)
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
    use std::time::Duration;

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
    use crate::WorkerAuthConfig;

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

    /// What the real socket proxy answered a worker beside a server without our label: the
    /// container, and its network. The server is not in the list.
    const OWN: &str = r#"{
        "Id": "b6d57f9e556ca724c9b2921c33316c7c31fa07986c6a18e8687de1b280723b7c",
        "Config": {"Hostname": "b6d57f9e556c"},
        "NetworkSettings": {"Networks": {"cashpilot-owned": {
            "Aliases": null, "DriverOpts": null, "Gateway": "172.29.0.1",
            "GlobalIPv6Address": "", "GlobalIPv6PrefixLen": 0, "IPAMConfig": null,
            "IPAddress": "172.29.0.4", "IPPrefixLen": 16, "IPv6Gateway": "",
            "NetworkID": "1bae03833b74"
        }}}
    }"#;
    const NETWORK: &str = r#"{
        "Attachable": false, "ConfigFrom": {"Network": ""}, "ConfigOnly": false,
        "Containers": {"b6d57f9e556c": {
            "Name": "cashpilot-worker", "IPv4Address": "172.29.0.4/16", "IPv6Address": ""
        }},
        "Driver": "bridge", "EnableIPv4": true, "EnableIPv6": false,
        "IPAM": {
            "Driver": "default", "Options": {},
            "Config": [{"Subnet": "172.29.0.0/16", "Gateway": "172.29.0.1"}]
        },
        "Id": "1bae03833b74", "Ingress": false, "Internal": false,
        "Labels": {"cashpilot.deployed-by": "worker"}, "Name": "cashpilot-owned",
        "Options": {}, "Scope": "local"
    }"#;
    const SERVER: &str = "172.29.0.2";

    /// A worker whose Docker gives `answers`. `null` is no answer at all, and the proxy refuses
    /// every other path.
    async fn beside_docker(answers: Value) -> WorkerState {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().fallback(async move |uri: Uri| {
            let path = uri.path();
            let at = path.find("/containers/").or(path.find("/networks/"));
            match answers.get(&path[at.unwrap_or(0)..]) {
                Some(Value::Null) => std::future::pending().await,
                Some(answer) => Json(answer.clone()).into_response(),
                None => StatusCode::FORBIDDEN.into_response(),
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
        state.hostname = "b6d57f9e556c".to_owned();
        state
    }

    /// Asks about `peer` after `change` changed the worker's container and its network.
    async fn inside(peer: &str, change: impl FnOnce(&mut Value, &mut Value)) -> bool {
        let mut own: Value = serde_json::from_str(OWN).unwrap();
        let mut network: Value = serde_json::from_str(NETWORK).unwrap();
        change(&mut own, &mut network);
        let answers = json!({
            "/containers/b6d57f9e556c/json": own,
            "/networks/1bae03833b74": network,
            // A second network, as Docker shows a macvlan.
            "/networks/77aa": {"Driver": "macvlan", "Scope": "local", "Options": {}},
        });
        let state = beside_docker(answers).await;
        on_a_local_bridge(&state, peer.parse().unwrap()).await
    }

    fn second_network(own: &mut Value, address: &str, bits: u8, id: &str) {
        own["NetworkSettings"]["Networks"]["second"] =
            json!({"IPAddress": address, "IPPrefixLen": bits, "Gateway": "", "NetworkID": id});
    }

    #[tokio::test]
    async fn the_server_of_a_normal_install_is_on_a_local_bridge() {
        assert!(inside(SERVER, |_, _| {}).await);
        assert!(inside("::ffff:172.29.0.2", |_, _| {}).await);
        // Found by its name, when Docker does not know the hostname as a name.
        let state = beside_docker(json!({
            "/containers/cashpilot-worker/json": serde_json::from_str::<Value>(OWN).unwrap(),
            "/networks/1bae03833b74": serde_json::from_str::<Value>(NETWORK).unwrap(),
        }));
        assert!(on_a_local_bridge(&state.await, SERVER.parse().unwrap()).await);
        // The proxy hides a second network without our label. Its addresses are elsewhere.
        assert!(
            inside(SERVER, |own, _| second_network(
                own,
                "172.31.0.3",
                16,
                "hidden"
            ))
            .await
        );
    }

    #[tokio::test]
    async fn a_network_that_can_leave_this_machine_is_no_local_bridge() {
        assert!(!inside(SERVER, |_, all| all["Driver"] = "overlay".into()).await);
        assert!(!inside(SERVER, |_, all| all["Scope"] = "swarm".into()).await);
        let named = json!({"com.docker.network.bridge.name": "br0"});
        assert!(!inside(SERVER, |_, all| all["Options"] = named).await);
    }

    #[tokio::test]
    async fn every_network_around_the_address_must_pass() {
        for id in ["77aa", "hidden", ""] {
            let second = |own: &mut Value, _: &mut Value| second_network(own, "172.29.0.9", 24, id);
            assert!(!inside(SERVER, second).await, "{id:?}");
        }
        let same = |own: &mut Value, _: &mut Value| {
            second_network(own, "172.29.0.9", 24, "1bae03833b74");
        };
        assert!(inside(SERVER, same).await, "both pass");
    }

    #[tokio::test]
    async fn a_gateway_is_nobody_s_neighbour() {
        let custom = |own: &mut Value, all: &mut Value| {
            own["NetworkSettings"]["Networks"]["cashpilot-owned"]["Gateway"] = "".into();
            all["IPAM"]["Config"][0]["Gateway"] = "172.29.0.254".into();
        };
        assert!(!inside("172.29.0.254", custom).await);
        assert!(inside(SERVER, custom).await);
        assert!(!inside("172.29.0.1", |_, _| {}).await);
        let only_ipv6 = |own: &mut Value, all: &mut Value| {
            own["NetworkSettings"]["Networks"]["cashpilot-owned"]["Gateway"] = "".into();
            all["IPAM"]["Config"][0]["Gateway"] = "fd00::1".into();
        };
        assert!(
            !inside(SERVER, only_ipv6).await,
            "the IPv4 gateway is not known"
        );
    }

    #[tokio::test]
    async fn what_docker_does_not_say_means_no() {
        assert!(!inside("172.30.0.2", |_, _| {}).await, "no such network");
        assert!(!inside("fd00::2", |_, _| {}).await, "IPv6");
        let hostname = "/Config/Hostname";
        let other =
            |own: &mut Value, _: &mut Value| *own.pointer_mut(hostname).unwrap() = "x".into();
        assert!(!inside(SERVER, other).await, "another container");
        for field in ["Driver", "Scope", "Options"] {
            let without = |_: &mut Value, all: &mut Value| {
                all.as_object_mut().unwrap().remove(field);
            };
            assert!(!inside(SERVER, without).await, "{field}");
        }
        for field in ["IPAddress", "IPPrefixLen", "NetworkID"] {
            let without = |own: &mut Value, _: &mut Value| {
                let network = own.pointer_mut("/NetworkSettings/Networks/cashpilot-owned");
                network.unwrap().as_object_mut().unwrap().remove(field);
            };
            assert!(!inside(SERVER, without).await, "{field}");
        }
        let no_gateway = |own: &mut Value, all: &mut Value| {
            own["NetworkSettings"]["Networks"]["cashpilot-owned"]["Gateway"] = "".into();
            all["IPAM"]["Config"] = json!([]);
        };
        assert!(!inside(SERVER, no_gateway).await, "the gateway");
        let state = beside_docker(json!({})).await;
        assert!(
            !on_a_local_bridge(&state, SERVER.parse().unwrap()).await,
            "nothing"
        );
    }

    #[tokio::test]
    async fn a_docker_that_never_answers_means_no_in_a_few_seconds() {
        let state = beside_docker(json!({"/containers/b6d57f9e556c/json": null})).await;
        let look = in_time(on_a_local_bridge(&state, SERVER.parse().unwrap()));
        assert_eq!(timeout(SOON, look).await, Ok(false));
    }
}
