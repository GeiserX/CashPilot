//! The way to a picture: over the pinned link, or over plain HTTP to a container beside this one.

use std::collections::HashSet;
use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use cashpilot_desktop_instances::InstanceId;
use cashpilot_desktop_instances_api::RuntimeError;
use cashpilot_desktop_stream_api::{StreamError, WorkerConnector, WorkerSocket};
use cashpilot_store_server::ServerStore;
use ring::rand::{SecureRandom, SystemRandom};

use super::{locale, problem};
use crate::worker_proxy::{open_worker_stream, try_worker};

pub(super) struct Ways<N> {
    pub store: Arc<ServerStore>,
    /// Whether an address is a container on one of this container's own networks.
    pub beside_us: N,
}

impl<N, F> Ways<N>
where
    N: Fn(IpAddr) -> F + Send + Sync,
    F: Future<Output = bool> + Send,
{
    /// The worker's addresses over which the picture and the keys may go without encryption.
    async fn near(&self, worker_id: i64) -> HashSet<IpAddr> {
        let mut near = HashSet::new();
        let Ok(Some(worker)) = try_worker(&self.store, worker_id) else {
            return near;
        };
        let Ok(url) = reqwest::Url::parse(&worker.url) else {
            return near;
        };
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            return near;
        };
        let host = host.trim_matches(['[', ']']);
        if let Ok(addresses) = tokio::net::lookup_host((host, port)).await {
            for address in addresses {
                if (self.beside_us)(address.ip()).await {
                    near.insert(address.ip());
                }
            }
        }
        near
    }
}

#[async_trait]
impl<N, F> WorkerConnector for Ways<N>
where
    N: Fn(IpAddr) -> F + Send + Sync,
    F: Future<Output = bool> + Send,
{
    async fn connect(&self, worker_id: i64, id: &InstanceId) -> Result<WorkerSocket, StreamError> {
        let unavailable = |why: &str| StreamError::Unavailable(why.to_owned());
        let near = match crate::fleet_links::is_pinned(&self.store, worker_id) {
            Ok(true) => HashSet::new(),
            Ok(false) => {
                let near = self.near(worker_id).await;
                if near.is_empty() {
                    return Err(unavailable(
                        "Pair this worker on the Fleet page first. A browser on another machine \
                         opens only over the pinned link",
                    ));
                }
                near
            }
            // It may be pinned, so plain HTTP is not an answer.
            Err(_) => {
                return Err(unavailable(
                    "The server could not read whether this worker is paired",
                ));
            }
        };
        let mut key = [0; 16];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| unavailable("No random numbers"))?;
        let headers = [
            ("sec-websocket-version".to_owned(), "13".to_owned()),
            ("sec-websocket-key".to_owned(), STANDARD.encode(key)),
        ];
        let stream = open_worker_stream(
            &self.store,
            worker_id,
            &format!("/api/desktops/{id}/stream"),
            "websocket",
            &headers,
            &locale(),
            // The address it connects to, so a name that changed in between does not pass.
            |address| near.contains(&address.ip()),
        )
        .await
        .map_err(|err| match problem(err) {
            RuntimeError::NotFound(why) => StreamError::NotFound(why.text),
            RuntimeError::Conflict(why) => StreamError::NotRunning(why.text),
            other => StreamError::Unavailable(other.to_string()),
        })?;
        Ok(WorkerSocket::from_upgraded(stream).await)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use axum::extract::ws::{Message, WebSocketUpgrade};
    use axum::http::HeaderMap;
    use axum::{Extension, Router, routing::get};
    use cashpilot_desktop_stream_api::{SessionCheck, SessionCheckError, Viewers, server_routes};
    use cashpilot_server_auth::{AuthMethod, Principal, Role, SessionManager};
    use cashpilot_store_server::OpenOptions;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::client_async;
    use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

    use super::*;

    const PAIR_FIRST: &str = "Pair this worker on the Fleet page first";

    fn lan_ip() -> IpAddr {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        socket.connect("192.0.2.1:9").unwrap();
        socket.local_addr().unwrap().ip()
    }

    struct SignedIn;

    #[async_trait]
    impl SessionCheck for SignedIn {
        async fn principal(&self, _: &str) -> Result<Option<Principal>, SessionCheckError> {
            Ok(Some(writer()))
        }
    }

    fn writer() -> Principal {
        Principal {
            uid: 2,
            username: "writer".into(),
            role: Role::Writer,
            method: AuthMethod::Session,
        }
    }

    struct Setup {
        _dir: tempfile::TempDir,
        store: Arc<ServerStore>,
        /// The `Authorization` of everything that reached the worker's port.
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Setup {
        /// A worker on plain HTTP that sends back every message with its bytes turned around.
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let options = OpenOptions {
                allow_ephemeral_key: true,
                ..Default::default()
            };
            let store = Arc::new(ServerStore::open(dir.path(), options).unwrap().0);
            let key = store.fernet().encrypt_value("worker-key").unwrap();
            let seen: Arc<Mutex<Vec<String>>> = Arc::default();
            let note = seen.clone();
            let app = Router::new().route(
                "/api/desktops/default/stream",
                get(move |headers: HeaderMap, upgrade: WebSocketUpgrade| {
                    let key = headers["authorization"].to_str().unwrap().to_owned();
                    note.lock().unwrap().push(key);
                    async move {
                        upgrade.on_upgrade(async |mut socket| {
                            while let Some(Ok(message)) = socket.recv().await {
                                if let Message::Binary(bytes) = message {
                                    let back: Vec<u8> = bytes.iter().rev().copied().collect();
                                    let _ = socket.send(Message::Binary(back.into())).await;
                                }
                            }
                        })
                    }
                }),
            );
            let listener = TcpListener::bind((lan_ip(), 0)).await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, app).await });
            store.with_connection(|db| {
                db.execute(
                    "INSERT INTO workers (id, client_id, name, url, status, api_key_enc,
                                          key_confirmed)
                     VALUES (1, 'box-1', 'box-1', ?1, 'online', ?2, 1)",
                    rusqlite::params![url, key],
                )
                .unwrap();
            });
            Self {
                _dir: dir,
                store,
                seen,
            }
        }

        async fn refused(&self, near: bool) -> String {
            let ways = Ways {
                store: self.store.clone(),
                beside_us: move |_| async move { near },
            };
            let Err(why) = ways.connect(1, &InstanceId::default_id()).await else {
                panic!("it was opened");
            };
            assert!(self.seen.lock().unwrap().is_empty(), "the worker was asked");
            why.to_string()
        }
    }

    /// From the page's WebSocket to the worker's and back.
    #[tokio::test]
    async fn a_message_reaches_a_worker_beside_us_over_plain_http_and_comes_back() {
        let setup = Setup::new().await;
        let ways = Ways {
            store: setup.store.clone(),
            beside_us: async |ip: IpAddr| ip == lan_ip(),
        };
        let app = server_routes(Viewers::default(), Arc::new(ways), Arc::new(SignedIn))
            .layer(Extension(writer()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });

        let base = format!("{host}/api/workers/1/desktops/default/stream");
        let cookie = format!("{}=token", SessionManager::session_cookie_name(""));
        let origin = format!("http://{host}");
        let _ = rustls::crypto::ring::default_provider().install_default();
        let ticket: serde_json::Value = reqwest::Client::new()
            .post(format!("http://{base}-ticket"))
            .header("origin", &origin)
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let ticket = ticket["ticket"].as_str().unwrap();
        let mut request = format!("ws://{base}?ticket={ticket}")
            .into_client_request()
            .unwrap();
        for (name, value) in [("origin", &origin), ("cookie", &cookie)] {
            request.headers_mut().insert(name, value.parse().unwrap());
        }
        let tcp = TcpStream::connect(host).await.unwrap();
        let (mut page, _) = client_async(request, tcp).await.unwrap();
        page.send(tungstenite::Message::Binary(b"abcd".to_vec().into()))
            .await
            .unwrap();
        let back = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let tungstenite::Message::Binary(bytes) = page.next().await.unwrap().unwrap() {
                    return bytes;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(back.as_ref(), b"dcba");
        assert_eq!(*setup.seen.lock().unwrap(), ["Bearer worker-key"]);
    }

    #[tokio::test]
    async fn a_worker_on_another_machine_must_be_paired_first() {
        let setup = Setup::new().await;
        let why = setup.refused(false).await;
        assert!(why.contains(PAIR_FIRST), "{why}");
    }

    #[tokio::test]
    async fn the_real_check_refuses_an_address_that_is_no_container_beside_us() {
        let setup = Setup::new().await;
        let ways = Ways {
            store: setup.store.clone(),
            beside_us: cashpilot_docker_peer::is_container_on_our_network,
        };
        let Err(why) = ways.connect(1, &InstanceId::default_id()).await else {
            panic!("it was opened");
        };
        assert!(why.to_string().contains(PAIR_FIRST), "{why}");
        assert!(setup.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_pin_that_cannot_be_read_never_means_plain_http() {
        let setup = Setup::new().await;
        setup.store.with_connection(|db| {
            db.execute_batch("ALTER TABLE worker_identities RENAME TO gone")
                .unwrap();
        });
        let why = setup.refused(true).await;
        assert!(why.contains("could not read whether"), "{why}");
    }

    #[tokio::test]
    async fn a_paired_worker_is_never_asked_over_plain_http() {
        let setup = Setup::new().await;
        setup.store.with_connection(|db| {
            db.execute(
                "INSERT INTO worker_identities (worker_id, endpoint_id) VALUES (1, ?1)",
                ["a".repeat(64)],
            )
            .unwrap();
        });
        setup.refused(true).await;
    }
}
