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

/// What the look at the way says, and how often it was asked for.
#[derive(Clone)]
struct Way(Arc<Mutex<(Result<(), StreamError>, usize)>>);

/// Whether the worker's viewer never answers, and how many wait for it.
#[derive(Clone, Default)]
struct Hangs(Arc<Mutex<(bool, usize)>>);

struct Worker(String, Way, Hangs);

#[async_trait]
impl WorkerConnector for Worker {
    async fn check(&self, worker_id: i64, id: &InstanceId) -> Result<(), StreamError> {
        assert_eq!((worker_id, id.as_str()), (7, "default"));
        let mut way = self.1.0.lock().unwrap();
        way.1 += 1;
        way.0.clone()
    }

    async fn connect(&self, _: i64, id: &InstanceId) -> Result<WorkerSocket, StreamError> {
        let hangs = {
            let mut hangs = self.2.0.lock().unwrap();
            hangs.1 += usize::from(hangs.0);
            hangs.0
        };
        if hangs {
            std::future::pending::<()>().await;
        }
        let tcp = TcpStream::connect(&self.0).await.unwrap();
        let url = format!("ws://{}/api/desktops/{id}/stream", self.0);
        let (socket, _) = client_async(url, tcp)
            .await
            .map_err(|err| StreamError::Unavailable(err.to_string()))?;
        // What any proxy hands over: a stream after the upgrade answer.
        Ok(WorkerSocket::from_upgraded(socket.into_inner()).await)
    }

    fn full(&self, full: Full) -> String {
        format!("full: {full:?}")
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
    way: Way,
    hangs: Hangs,
}

async fn setup(principal: Principal) -> Setup {
    let containers = Containers::default();
    let worker = serve(worker_routes(Arc::new(containers.clone()))).await;
    let viewers = Viewers::default();
    let login = Login(Arc::new(Mutex::new(Ok(Some(principal.clone())))));
    let way = Way(Arc::new(Mutex::new((Ok(()), 0))));
    let hangs = Hangs::default();
    let app = server_routes(
        viewers.clone(),
        Arc::new(Worker(worker, way.clone(), hangs.clone())),
        Arc::new(login.clone()),
    )
    .layer(Extension(principal));
    Setup {
        host: serve(app).await,
        viewers,
        containers,
        login,
        way,
        hangs,
    }
}

impl Setup {
    async fn ticket(&self, origin: Option<&str>) -> (u16, String) {
        let (status, answer) = self.ask_for_a_ticket(origin).await;
        let ticket = answer
            .split_once("\"ticket\":\"")
            .map(|(_, rest)| rest[..64].to_owned())
            .unwrap_or_default();
        (status, ticket)
    }

    async fn ask_for_a_ticket(&self, origin: Option<&str>) -> (u16, String) {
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
        (answer[9..12].parse().unwrap(), answer)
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
        decoder.push(Instant::now(), &chunk[..n], &mut got).unwrap();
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
async fn a_closed_way_is_told_instead_of_a_ticket() {
    let s = setup(who(Role::Writer, AuthMethod::Session)).await;
    let ours = s.ours();
    let why = || "the whole reason".to_owned();
    for (refusal, expected) in [
        (StreamError::NotFound(why()), 404),
        (StreamError::NotRunning(why()), 409),
        (StreamError::Unavailable(why()), 502),
        (StreamError::Internal(why()), 500),
    ] {
        s.way.0.lock().unwrap().0 = Err(refusal);
        let (status, answer) = s.ask_for_a_ticket(Some(&ours)).await;
        assert_eq!(status, expected);
        let body = answer.split_once("\r\n\r\n").unwrap().1;
        assert_eq!(body, r#"{"detail":"the whole reason"}"#);
    }
    // Nothing reached the worker's viewer.
    assert!(s.containers.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_rights_the_way_is_not_even_looked_at() {
    let hidden = StreamError::NotFound("no such browser".into());
    for (role, method, foreign) in [
        (Role::Viewer, AuthMethod::Session, false),
        (Role::Owner, AuthMethod::Bearer, false),
        (Role::Owner, AuthMethod::Session, true),
    ] {
        let s = setup(who(role, method)).await;
        let origin = if foreign {
            "http://evil.example".into()
        } else {
            s.ours()
        };
        let open = s.ask_for_a_ticket(Some(&origin)).await;
        s.way.0.lock().unwrap().0 = Err(hidden.clone());
        let closed = s.ask_for_a_ticket(Some(&origin)).await;
        assert_eq!(open.0, 403);
        let body = |answer: &str| answer.split_once("\r\n\r\n").unwrap().1.to_owned();
        assert_eq!(body(&open.1), body(&closed.1));
        assert_eq!(s.way.0.lock().unwrap().1, 0);
    }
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

/// Asks again until `done`, for what the other side does a moment later.
async fn soon<T>(mut ask: impl AsyncFnMut() -> Option<T>) -> T {
    let asked = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(found) = ask().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    asked.await.expect("it did not happen in time")
}

#[tokio::test]
async fn the_fourth_viewer_is_told_why_and_a_closed_tab_makes_room() {
    let s = setup(who(Role::Writer, AuthMethod::Session)).await;
    let ours = s.ours();
    // Given while there was room.
    let early = s.ticket(Some(&ours)).await.1;
    let mut pages = Vec::new();
    for _ in 0..MAX_OPEN_PER_BROWSER {
        let ticket = s.ticket(Some(&ours)).await.1;
        pages.push(s.open(&ticket, Some(&ours), &[]).await.unwrap());
    }
    let looked = s.way.0.lock().unwrap().1;
    let (status, answer) = s.ask_for_a_ticket(Some(&ours)).await;
    assert_eq!(status, 429);
    let body = answer.split_once("\r\n\r\n").unwrap().1;
    assert_eq!(body, r#"{"detail":"full: Browser"}"#);
    assert_eq!(s.way.0.lock().unwrap().1, looked, "the worker was asked");
    assert_eq!(s.open(&early, Some(&ours), &[]).await.err(), Some(429));
    assert_eq!(s.containers.0.lock().unwrap().len(), MAX_OPEN_PER_BROWSER);

    // The tab goes without a word, and its relay ends with it.
    drop(pages.remove(0));
    let started = Instant::now();
    soon(async || (s.ticket(Some(&ours)).await.0 == 200).then_some(())).await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "it kept its place"
    );
    drop(s.containers.0.lock().unwrap().remove(0));
    let ticket = async || s.ticket(Some(&ours)).await.1;
    let again = soon(async || s.open(&ticket().await, Some(&ours), &[]).await.ok()).await;
    drop((pages, again));
}

/// A server that does not count, or counts wrong, starts no fourth relay.
#[tokio::test]
async fn the_worker_counts_its_relays_itself() {
    let containers = Containers::default();
    let host = serve(worker_routes(Arc::new(containers.clone()))).await;
    let open = async |id: &str| {
        let tcp = TcpStream::connect(&host).await.unwrap();
        let url = format!("ws://{host}/api/desktops/{id}/stream");
        match client_async(url, tcp).await {
            Ok((socket, _)) => Ok(socket),
            Err(tokio_tungstenite::tungstenite::Error::Http(answer)) => {
                Err(answer.status().as_u16())
            }
            Err(other) => panic!("{other}"),
        }
    };
    let mut links = Vec::new();
    for _ in 0..MAX_OPEN_PER_BROWSER {
        links.push(open("default").await.unwrap());
    }
    assert_eq!(open("default").await.err(), Some(429));
    assert_eq!(containers.0.lock().unwrap().len(), MAX_OPEN_PER_BROWSER);
    assert!(open("second").await.is_ok());

    drop(links.remove(0));
    drop(containers.0.lock().unwrap().remove(0));
    let again = soon(async || open("default").await.ok()).await;
    assert_eq!(open("default").await.err(), Some(429));
    drop((links, again));
}

/// A phone that lost its network says no good-bye. Its viewer must not hold a place for the
/// fifteen minutes of the idle limit.
#[tokio::test]
async fn a_page_that_answers_no_ping_is_closed() {
    let s = setup(who(Role::Writer, AuthMethod::Session)).await;
    let ours = s.ours();
    let ticket = s.ticket(Some(&ours)).await.1;
    // Nobody reads it, so nobody answers.
    let page = s.open(&ticket, Some(&ours), &[]).await.unwrap();
    let mut relay = s.containers.0.lock().unwrap().pop().unwrap();
    let mut chunk = [0; 4096];
    let ended = async { while relay.read(&mut chunk).await.unwrap() > 0 {} };
    let started = Instant::now();
    tokio::time::timeout(PAGE_SILENCE + Duration::from_secs(5), ended)
        .await
        .expect("the silent page kept its relay");
    assert!(started.elapsed() > PAGE_SILENCE - Duration::from_secs(5));
    drop(page);
}

#[tokio::test]
async fn a_logout_ends_viewers_that_still_wait_for_the_worker() {
    let s = setup(who(Role::Writer, AuthMethod::Session)).await;
    let ours = s.ours();
    s.hangs.0.lock().unwrap().0 = true;
    let open = async || {
        let ticket = s.ticket(Some(&ours)).await.1;
        let open = s.open(&ticket, Some(&ours), &[]);
        let answer = tokio::time::timeout(Duration::from_secs(5), open).await;
        answer.expect("the viewer went on waiting").err()
    };
    let logout = async {
        soon(async || (s.hangs.0.lock().unwrap().1 == MAX_OPEN_PER_BROWSER).then_some(())).await;
        let full = s.ticket(Some(&ours)).await.0;
        s.viewers.close_session("cookie");
        full
    };
    let (a, b, c, full) = tokio::join!(open(), open(), open(), logout);
    assert_eq!((a, b, c), (Some(403), Some(403), Some(403)));
    assert_eq!(full, 429);
    assert_eq!(s.ticket(Some(&ours)).await.0, 200, "a place stayed taken");
}
