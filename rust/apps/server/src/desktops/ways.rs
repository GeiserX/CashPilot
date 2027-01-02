//! The way to a picture: over the pinned link, or over plain HTTP to a container beside this one.

use std::collections::HashSet;
use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::STANDARD};
use cashpilot_desktop_instances::{DesktopInstance, InstanceId, InstanceStatus};
use cashpilot_desktop_instances_api::RuntimeError;
use cashpilot_desktop_stream_api::{
    Full, MAX_OPEN_PER_BROWSER, MAX_OPEN_PER_USER, StreamError, WorkerConnector, WorkerSocket,
};
use cashpilot_store_server::ServerStore;
use reqwest::Method;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;

use super::{ANSWER_WAIT, LOOK_WAIT, REFUSAL, in_words, locale, problem, say, too_old};
use crate::worker_proxy::{WorkerStream, open_worker_stream, proxy_to_worker, try_worker};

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

    /// The addresses that may be reached without encryption. Empty for a paired worker, which is
    /// only reached over its pinned link.
    async fn way(&self, worker_id: i64) -> Result<HashSet<IpAddr>, StreamError> {
        match try_worker(&self.store, worker_id) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(StreamError::NotFound(say(
                    "api.worker_not_found",
                    json!({}),
                )));
            }
            Err(err) => return Err(refused(problem(err))),
        }
        let unavailable = |key| Err(StreamError::Unavailable(say(key, json!({}))));
        match crate::fleet_links::is_pinned(&self.store, worker_id) {
            Ok(true) => Ok(HashSet::new()),
            Ok(false) => {
                let near = self.near(worker_id).await;
                if near.is_empty() {
                    return unavailable("api.browser_pair_first");
                }
                Ok(near)
            }
            // It may be pinned, so plain HTTP is not an answer.
            Err(err) => {
                eprintln!("WARNING: The pairing of worker {worker_id} could not be read: {err}");
                unavailable("api.browser_pairing_unread")
            }
        }
    }

    /// Asks the worker for this one browser. That starts no viewer there.
    async fn running(&self, worker_id: i64, id: &InstanceId) -> Result<(), StreamError> {
        let answer = proxy_to_worker(
            &self.store,
            None,
            worker_id,
            Method::GET,
            &format!("/api/desktops/{id}"),
            None,
            None,
            None,
            &locale(),
            ANSWER_WAIT,
        )
        .await
        .map_err(|err| {
            // A worker from before 4.1 has no such route. Ours says which browser is missing.
            let old = err.status == StatusCode::NOT_FOUND && err.detail["error"] != REFUSAL;
            refused(if old { too_old() } else { problem(err) })
        })?;
        let desktop: DesktopInstance = serde_json::from_value(answer).map_err(|_| {
            StreamError::Unavailable(say("api.browser_answer_unreadable", json!({})))
        })?;
        let why = match desktop.status {
            InstanceStatus::Running => return Ok(()),
            InstanceStatus::Starting => say("api.browser_starting", json!({})),
            _ => match &desktop.status_reason {
                Some(reason) => in_words(reason),
                None => say("api.browser_not_running", json!({})),
            },
        };
        Err(StreamError::NotRunning(why))
    }
}

impl<N> Ways<N> {
    /// Asks for the viewer. Without encryption only at one of the addresses in `near`.
    async fn open(
        &self,
        worker_id: i64,
        id: &InstanceId,
        near: &HashSet<IpAddr>,
        headers: &[(String, String)],
    ) -> Result<WorkerStream, StreamError> {
        open_worker_stream(
            &self.store,
            worker_id,
            &format!("/api/desktops/{id}/stream"),
            "websocket",
            headers,
            &locale(),
            // The address it connects to, so a name that changed in between does not pass.
            |address| near.contains(&address.ip()),
        )
        .await
        .map_err(|err| match err.status {
            StatusCode::FORBIDDEN => {
                StreamError::Unavailable(say("api.browser_pair_first", json!({})))
            }
            _ => refused(problem(err)),
        })
    }

    /// Asks a worker beside us whether it takes us for a neighbour too: it knows more about its
    /// network. Without a WebSocket key it opens nothing and answers something else than 403.
    async fn takes_us(
        &self,
        worker_id: i64,
        id: &InstanceId,
        near: &HashSet<IpAddr>,
    ) -> Result<(), StreamError> {
        let pair_first = say("api.browser_pair_first", json!({}));
        match self.open(worker_id, id, near, &[]).await {
            Err(StreamError::Unavailable(why)) if why == pair_first => {
                Err(StreamError::Unavailable(why))
            }
            _ => Ok(()),
        }
    }
}

fn refused(err: RuntimeError) -> StreamError {
    match err {
        RuntimeError::NotFound(why) => StreamError::NotFound(why.text),
        RuntimeError::Conflict(why) => StreamError::NotRunning(why.text),
        RuntimeError::Internal(why) => StreamError::Internal(why.text),
        other => StreamError::Unavailable(other.to_string()),
    }
}

#[async_trait]
impl<N, F> WorkerConnector for Ways<N>
where
    N: Fn(IpAddr) -> F + Send + Sync,
    F: Future<Output = bool> + Send,
{
    async fn check(&self, worker_id: i64, id: &InstanceId) -> Result<(), StreamError> {
        let look = async {
            let near = self.way(worker_id).await?;
            self.running(worker_id, id).await?;
            if near.is_empty() {
                return Ok(());
            }
            self.takes_us(worker_id, id, &near).await
        };
        tokio::time::timeout(LOOK_WAIT, look)
            .await
            .unwrap_or_else(|_| {
                Err(StreamError::Unavailable(say(
                    "api.browser_viewer_silent",
                    json!({}),
                )))
            })
    }

    async fn connect(&self, worker_id: i64, id: &InstanceId) -> Result<WorkerSocket, StreamError> {
        let near = self.way(worker_id).await?;
        let mut key = [0; 16];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| StreamError::Unavailable("No random numbers".into()))?;
        let headers = [
            ("sec-websocket-version".to_owned(), "13".to_owned()),
            ("sec-websocket-key".to_owned(), STANDARD.encode(key)),
        ];
        let stream = self.open(worker_id, id, &near, &headers).await?;
        Ok(WorkerSocket::from_upgraded(stream).await)
    }

    fn full(&self, full: Full) -> String {
        let (key, max) = match full {
            Full::Browser => ("api.browser_viewers_browser", MAX_OPEN_PER_BROWSER),
            Full::User => ("api.browser_viewers_user", MAX_OPEN_PER_USER),
        };
        say(key, json!({ "max": max }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use axum::extract::ws::{Message, WebSocketUpgrade};
    use axum::http::HeaderMap;
    use axum::{Extension, Json, Router, routing::get};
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

    /// What the worker answers about the browser. `None`: nothing at all.
    type Look = Option<(u16, serde_json::Value)>;

    fn running() -> serde_json::Value {
        json!({"id": "default", "name": "Browser", "status": "running"})
    }

    struct Setup {
        _dir: tempfile::TempDir,
        store: Arc<ServerStore>,
        /// The `Authorization` of everything that opened a viewer at the worker.
        seen: Arc<Mutex<Vec<String>>>,
        desktop: Arc<Mutex<Look>>,
        /// How often the worker was asked for the browser.
        looked: Arc<Mutex<usize>>,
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
            let desktop: Arc<Mutex<Look>> = Arc::new(Mutex::new(Some((200, running()))));
            let answer = desktop.clone();
            let looked: Arc<Mutex<usize>> = Arc::default();
            let count = looked.clone();
            let look = get(async move || {
                *count.lock().unwrap() += 1;
                let answer = answer.lock().unwrap().clone();
                match answer {
                    Some((status, body)) => (StatusCode::from_u16(status).unwrap(), Json(body)),
                    None => std::future::pending().await,
                }
            });
            let app = Router::new().route("/api/desktops/default", look).route(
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
                desktop,
                looked,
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

        /// What the page gets when it asks for a ticket.
        async fn ticket(&self, near: bool, role: Role) -> (u16, serde_json::Value) {
            let ways = Ways {
                store: self.store.clone(),
                beside_us: move |_| async move { near },
            };
            let app = server_routes(Viewers::default(), Arc::new(ways), Arc::new(SignedIn))
                .layer(Extension(Principal { role, ..writer() }));
            let request =
                axum::http::Request::post("/api/workers/1/desktops/default/stream-ticket")
                    .header("host", "pilot.example")
                    .header("origin", "http://pilot.example")
                    .header(
                        "cookie",
                        format!("{}=token", SessionManager::session_cookie_name("")),
                    )
                    .body(axum::body::Body::empty())
                    .unwrap();
            let answer = tower::ServiceExt::oneshot(app, request).await.unwrap();
            let status = answer.status().as_u16();
            let body = axum::body::to_bytes(answer.into_body(), 1 << 16)
                .await
                .unwrap();
            assert!(
                self.seen.lock().unwrap().is_empty(),
                "a viewer was opened at the worker"
            );
            (status, serde_json::from_slice(&body).unwrap())
        }

        fn says(&self, look: Look) {
            *self.desktop.lock().unwrap() = look;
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
        #[allow(deprecated)]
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
    async fn a_ticket_is_given_when_the_browser_runs() {
        let setup = Setup::new().await;
        let (status, body) = setup.ticket(true, Role::Writer).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["ticket"].as_str().unwrap().len(), 64);
        assert_eq!(*setup.looked.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_full_browser_and_a_full_person_have_a_text_with_the_limit() {
        let setup = Setup::new().await;
        let ways = Ways {
            store: setup.store.clone(),
            beside_us: async |_: IpAddr| true,
        };
        for (full, text) in [
            (Full::Browser, "open in as many places as allowed (3)"),
            (Full::User, "as many browser screens open as allowed (8)"),
        ] {
            let said = ways.full(full);
            assert!(said.contains(text), "{said}");
        }
    }

    #[tokio::test]
    async fn no_ticket_without_a_paired_worker() {
        let setup = Setup::new().await;
        let refusal = json!({ "detail": say("api.browser_pair_first", json!({})) });
        assert_eq!(setup.ticket(false, Role::Writer).await, (502, refusal));
        assert_eq!(*setup.looked.lock().unwrap(), 0);
    }

    /// It knows more about its network than we do, such as a bridge with a real network card.
    #[tokio::test]
    async fn no_ticket_when_the_worker_does_not_take_us_for_a_neighbour() {
        let setup = Setup::new().await;
        let app = Router::new()
            .route("/api/desktops/default", get(async || Json(running())))
            .route(
                "/api/desktops/default/stream",
                get(async || StatusCode::FORBIDDEN),
            );
        let listener = TcpListener::bind((lan_ip(), 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        setup.store.with_connection(|db| {
            db.execute("UPDATE workers SET url = ?1", [url]).unwrap();
        });
        let why = say("api.browser_pair_first", json!({}));
        let refusal = json!({ "detail": why });
        assert_eq!(setup.ticket(true, Role::Writer).await, (502, refusal));
        assert!(setup.refused(true).await.contains(&why));
    }

    #[tokio::test]
    async fn no_ticket_when_the_pairing_or_the_worker_cannot_be_found() {
        let setup = Setup::new().await;
        setup.store.with_connection(|db| {
            db.execute_batch("ALTER TABLE worker_identities RENAME TO gone")
                .unwrap();
        });
        let refusal = json!({ "detail": say("api.browser_pairing_unread", json!({})) });
        assert_eq!(setup.ticket(true, Role::Writer).await, (502, refusal));

        let setup = Setup::new().await;
        setup.store.with_connection(|db| {
            db.execute("DELETE FROM workers", []).unwrap();
        });
        let refusal = json!({ "detail": say("api.worker_not_found", json!({})) });
        assert_eq!(setup.ticket(true, Role::Writer).await, (404, refusal));
    }

    #[tokio::test]
    async fn no_ticket_when_the_worker_is_silent() {
        let setup = Setup::new().await;
        setup.says(None);
        let answer = tokio::time::timeout(LOOK_WAIT * 2, setup.ticket(true, Role::Writer));
        let refusal = json!({ "detail": say("api.browser_viewer_silent", json!({})) });
        assert_eq!(answer.await.expect("it waited too long"), (502, refusal));
    }

    #[tokio::test]
    async fn no_ticket_for_a_browser_that_does_not_run() {
        let setup = Setup::new().await;
        let mut held = running();
        held["status"] = "held".into();
        held["status_reason"] = json!({"code": "reason.browser.no_proxy", "params": {}});
        let not_running = say("api.browser_not_running", json!({}));
        let mut looks = vec![(held, say("reason.browser.no_proxy", json!({})))];
        for (status, why) in [
            ("stopped", &not_running),
            ("error", &not_running),
            ("starting", &say("api.browser_starting", json!({}))),
        ] {
            let mut desktop = running();
            desktop["status"] = status.into();
            looks.push((desktop, why.clone()));
        }
        for (desktop, why) in looks {
            setup.says(Some((200, desktop)));
            let answer = setup.ticket(true, Role::Writer).await;
            assert_eq!(answer, (409, json!({ "detail": why })));
        }

        let gone = json!({"error": "browser", "code": "reason.browser.not_found",
                          "params": {"browser": "default"}});
        setup.says(Some((404, json!({ "detail": gone }))));
        let why = say("reason.browser.not_found", json!({"browser": "default"}));
        let answer = setup.ticket(true, Role::Writer).await;
        assert_eq!(answer, (404, json!({ "detail": why })));
    }

    #[tokio::test]
    async fn a_worker_from_before_4_1_is_called_too_old() {
        let setup = Setup::new().await;
        setup.says(Some((404, json!({ "detail": "Not Found" }))));
        let refusal = json!({ "detail": say("api.browser_worker_too_old", json!({})) });
        assert_eq!(setup.ticket(true, Role::Writer).await, (409, refusal));
    }

    #[tokio::test]
    async fn without_rights_nothing_is_learned_about_the_worker() {
        let here = Setup::new().await;
        let gone = Setup::new().await;
        gone.store.with_connection(|db| {
            db.execute("DELETE FROM workers", []).unwrap();
        });
        let answer = here.ticket(true, Role::Viewer).await;
        assert_eq!(answer.0, 403);
        assert_eq!(answer, gone.ticket(true, Role::Viewer).await);
        assert_eq!(*here.looked.lock().unwrap(), 0);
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
