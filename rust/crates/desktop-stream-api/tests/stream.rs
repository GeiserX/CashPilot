#![cfg(feature = "server")]
//! Real sockets: page -> server -> worker -> a pretend relay.

use async_trait::async_trait;
use axum::{Extension, Router};
use cashpilot_desktop_instances::InstanceId;
use cashpilot_desktop_stream_api::*;
use cashpilot_server_auth::{AuthMethod, Principal, Role};
use cashpilot_viewer_frames::Decoder;
use futures_util::{SinkExt, StreamExt};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex, split},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::{
    client_async,
    tungstenite::{Message, client::IntoClientRequest},
};

fn who(role: Role, method: AuthMethod) -> Principal {
    Principal {
        uid: 1,
        username: "someone".into(),
        role,
        method,
    }
}

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    host
}

/// Gives the test the container's side of each relay.
#[derive(Clone, Default)]
struct Containers(Arc<Mutex<Vec<DuplexStream>>>);

#[async_trait]
impl DisplayOpener for Containers {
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

struct Worker(String);

#[async_trait]
impl WorkerConnector for Worker {
    async fn connect(&self, _: i64, id: &InstanceId) -> Result<WorkerSocket, StreamError> {
        let tcp = TcpStream::connect(&self.0).await.unwrap();
        let url = format!("ws://{}/api/desktops/{id}/stream", self.0);
        let (socket, _) = client_async(url, tcp).await.unwrap();
        // What any proxy hands over: a stream after the upgrade answer.
        Ok(WorkerSocket::from_upgraded(socket.into_inner()).await)
    }
}

type Answer = Result<Option<Principal>, SessionCheckError>;

#[derive(Clone)]
struct Login(Arc<Mutex<Answer>>);

#[async_trait]
impl SessionCheck for Login {
    async fn principal(&self, token: &str) -> Answer {
        assert_eq!(token, "cookie");
        self.0.lock().unwrap().clone()
    }
}

struct Setup {
    host: String,
    viewers: Viewers,
    containers: Containers,
    login: Login,
}

async fn setup(principal: Principal) -> Setup {
    let containers = Containers::default();
    let worker = serve(worker_routes(Arc::new(containers.clone()))).await;
    let viewers = Viewers::default();
    let login = Login(Arc::new(Mutex::new(Ok(Some(principal.clone())))));
    let app = server_routes(
        viewers.clone(),
        Arc::new(Worker(worker)),
        Arc::new(login.clone()),
    )
    .layer(Extension(principal));
    Setup {
        host: serve(app).await,
        viewers,
        containers,
        login,
    }
}

impl Setup {
    async fn ticket(&self, origin: Option<&str>) -> (u16, String) {
        let mut tcp = TcpStream::connect(&self.host).await.unwrap();
        let origin = origin
            .map(|o| format!("Origin: {o}\r\n"))
            .unwrap_or_default();
        let name = cashpilot_server_auth::SessionManager::session_cookie_name("");
        let request = format!(
            "POST /api/workers/7/desktops/default/stream-ticket HTTP/1.1\r\nHost: {}\r\n{origin}Cookie: {name}=cookie\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            self.host
        );
        tcp.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        tcp.read_to_string(&mut answer).await.unwrap();
        let status = answer[9..12].parse().unwrap();
        let ticket = answer
            .split_once("\"ticket\":\"")
            .map(|(_, rest)| rest[..64].to_owned())
            .unwrap_or_default();
        (status, ticket)
    }

    async fn open(
        &self,
        ticket: &str,
        origin: Option<&str>,
        extra: &[(&'static str, &str)],
    ) -> Result<tokio_tungstenite::WebSocketStream<TcpStream>, u16> {
        let url = format!(
            "ws://{}/api/workers/7/desktops/default/stream?ticket={ticket}",
            self.host
        );
        let mut request = url.into_client_request().unwrap();
        let headers = request.headers_mut();
        let name = cashpilot_server_auth::SessionManager::session_cookie_name("");
        headers.insert("cookie", format!("{name}=cookie").parse().unwrap());
        if let Some(origin) = origin {
            headers.insert("origin", origin.parse().unwrap());
        }
        for (key, value) in extra {
            headers.insert(*key, value.parse().unwrap());
        }
        let tcp = TcpStream::connect(&self.host).await.unwrap();
        match client_async(request, tcp).await {
            Ok((socket, _)) => Ok(socket),
            Err(tokio_tungstenite::tungstenite::Error::Http(answer)) => {
                Err(answer.status().as_u16())
            }
            Err(other) => panic!("{other}"),
        }
    }

    fn ours(&self) -> String {
        format!("http://{}", self.host)
    }
}

#[tokio::test]
async fn bytes_go_both_ways_and_closing_ends_the_relay() {
    let s = setup(who(Role::Owner, AuthMethod::Session)).await;
    let ours = s.ours();
    let (status, ticket) = s.ticket(Some(&ours)).await;
    assert_eq!(status, 200);
    let mut page = s.open(&ticket, Some(&ours), &[]).await.unwrap();
    let mut relay = s.containers.0.lock().unwrap().pop().unwrap();

    relay.write_all(b"RFB 003.008\n").await.unwrap();
    loop {
        match page.next().await.unwrap().unwrap() {
            Message::Binary(bytes) => {
                assert_eq!(&bytes[..], b"RFB 003.008\n");
                break;
            }
            Message::Ping(_) => {}
            other => panic!("{other:?}"),
        }
    }

    // More than one frame holds.
    let sent: Vec<u8> = (0..40_000_u32).map(|n| n as u8).collect();
    page.send(Message::Binary(sent.clone().into()))
        .await
        .unwrap();
    let mut decoder = Decoder::new(Instant::now());
    let (mut got, mut chunk) = (Vec::new(), [0; 4096]);
    while got.len() < sent.len() {
        let n = relay.read(&mut chunk).await.unwrap();
        decoder.push(&chunk[..n], Instant::now(), &mut got).unwrap();
    }
    assert_eq!(got, sent);

    s.viewers.close_session("cookie");
    // The relay's input ends, so it exits.
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        while relay.read(&mut chunk).await.unwrap() > 0 {}
    });
    ended.await.expect("the relay was left running");
    assert_eq!(s.open(&ticket, Some(&ours), &[]).await.err(), Some(403));
}

#[tokio::test]
async fn only_our_own_page_with_a_login_cookie_opens_a_viewer() {
    let s = setup(who(Role::Writer, AuthMethod::Session)).await;
    let ours = s.ours();
    for origin in [None, Some("http://evil.example"), Some("null")] {
        assert_eq!(s.ticket(origin).await.0, 403, "{origin:?}");
        let ticket = s.ticket(Some(&ours)).await.1;
        assert_eq!(
            s.open(&ticket, origin, &[]).await.err(),
            Some(403),
            "{origin:?}"
        );
        let fetch = [("sec-fetch-site", "none")];
        assert_eq!(
            s.open(&ticket, origin, &fetch).await.err(),
            Some(403),
            "{origin:?}"
        );
    }
    assert_eq!(s.open("", Some(&ours), &[]).await.err(), Some(403));

    for (role, method) in [
        (Role::Viewer, AuthMethod::Session),
        (Role::Reader, AuthMethod::Session),
        (Role::Fleet, AuthMethod::Bearer),
        (Role::Owner, AuthMethod::Bearer),
    ] {
        let s = setup(who(role, method)).await;
        let ours = s.ours();
        assert_eq!(s.ticket(Some(&ours)).await.0, 403, "{role:?} {method:?}");
        assert_eq!(s.open("x", Some(&ours), &[]).await.err(), Some(403));
        assert!(s.containers.0.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_login_that_ended_or_cannot_be_checked_closes_the_viewer() {
    let other = Principal {
        uid: 2,
        ..who(Role::Owner, AuthMethod::Session)
    };
    let answers: [Answer; 4] = [
        Ok(None),
        Err(SessionCheckError),
        Ok(Some(who(Role::Viewer, AuthMethod::Session))),
        Ok(Some(other)),
    ];
    let viewers = answers.map(|answer| async move {
        let s = setup(who(Role::Owner, AuthMethod::Session)).await;
        let ours = s.ours();
        let ticket = s.ticket(Some(&ours)).await.1;
        let mut page = s.open(&ticket, Some(&ours), &[]).await.unwrap();
        *s.login.0.lock().unwrap() = answer.clone();
        let closed = tokio::time::timeout(RECHECK_EVERY * 2, async {
            while let Some(Ok(Message::Ping(_) | Message::Binary(_))) = page.next().await {}
        });
        assert!(closed.await.is_ok(), "{answer:?} left the viewer open");
    });
    let [a, b, c, d] = viewers;
    tokio::join!(a, b, c, d);
}
