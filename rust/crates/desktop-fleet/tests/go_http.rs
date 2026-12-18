//! The Go-style server deadlines of `go_http::serve_go_style`, on real sockets.
//!
//! Go `net/http` (`(*conn).serve`, `readRequest`): the head deadline starts when a
//! request starts (connection accept, or the first byte after an idle wait); the
//! whole-request read deadline from the same start covers the body; the write deadline
//! starts when the head is read; an idle kept-alive connection waits `IdleTimeout`.
//! Short timeouts keep the tests fast; the production values are checked against Go in
//! `go_http_server_timeouts_match_go`.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::routing::{get, post};
use cashpilot_desktop_fleet::{
    FLEET_API_TIMEOUTS, GoServerTimeouts, WORKER_API_TIMEOUTS, serve_go_style,
};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const SHORT: GoServerTimeouts = GoServerTimeouts {
    read_header: Duration::from_millis(400),
    read: Duration::from_millis(1200),
    write: Some(Duration::from_millis(600)),
    idle: Duration::from_millis(1600),
};

fn app() -> Router {
    Router::new()
        .route(
            "/peer",
            get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
        )
        .route("/echo", post(|body: Bytes| async move { body }))
        .route(
            "/slow",
            post(|body: Bytes| async move {
                tokio::time::sleep(Duration::from_millis(1800)).await;
                body
            }),
        )
        .route(
            "/endless",
            get(|| async {
                Body::new(Endless {
                    pause: Box::pin(tokio::time::sleep(Duration::ZERO)),
                })
            }),
        )
}

/// A response body without end: a 64 KiB chunk every 2 ms. Whatever the platform's
/// socket buffers take, only the write deadline can end it.
struct Endless {
    pause: std::pin::Pin<Box<tokio::time::Sleep>>,
}

impl http_body::Body for Endless {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        if self.pause.as_mut().poll(cx).is_pending() {
            return std::task::Poll::Pending;
        }
        let next = tokio::time::Instant::now() + Duration::from_millis(2);
        self.pause.as_mut().reset(next);
        std::task::Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::from(vec![
            b'x';
            1 << 16
        ])))))
    }
}

async fn start(t: GoServerTimeouts) -> (SocketAddr, CancellationToken) {
    let (addr, cancel, _server) = start_joinable(t).await;
    (addr, cancel)
}

/// [`start`], with the server task's handle.
async fn start_joinable(
    t: GoServerTimeouts,
) -> (SocketAddr, CancellationToken, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = CancellationToken::new();
    let server = tokio::spawn(serve_go_style(listener, app(), t, cancel.clone()));
    (addr, cancel, server)
}

/// Read one HTTP/1.1 response with a Content-Length body; `None` when the server
/// closed the connection first. A server that neither answers nor closes within 10 s
/// fails the test instead of hanging the suite (the slowest reply here takes 1.8 s).
async fn read_response(s: &mut TcpStream) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(10), read_response_unbounded(s))
        .await
        .expect("no response within 10 s")
}

async fn read_response_unbounded(s: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse::<usize>().unwrap());
            if buf.len() >= end + 4 + len {
                return Some(String::from_utf8_lossy(&buf[end + 4..end + 4 + len]).into_owned());
            }
        }
        match s.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

/// Wait until the server closes `s`; returns how long that took from `since`.
async fn closed_after(s: &mut TcpStream, since: Instant, limit: Duration) -> Duration {
    let mut chunk = [0u8; 4096];
    let res = tokio::time::timeout(limit, async {
        loop {
            match s.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    })
    .await;
    assert!(res.is_ok(), "the connection was still open after {limit:?}");
    since.elapsed()
}

/// Like [`closed_after`], and the server sent nothing before it closed.
async fn closed_silently_after(s: &mut TcpStream, since: Instant, limit: Duration) -> Duration {
    let mut chunk = [0u8; 4096];
    let mut got = Vec::new();
    let res = tokio::time::timeout(limit, async {
        loop {
            match s.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => got.extend_from_slice(&chunk[..n]),
            }
        }
    })
    .await;
    assert!(res.is_ok(), "the connection was still open after {limit:?}");
    assert!(
        got.is_empty(),
        "the server answered before it closed: {:?}",
        String::from_utf8_lossy(&got)
    );
    since.elapsed()
}

#[test]
fn go_http_server_timeouts_match_go() {
    // worker_api.go:263-270
    assert_eq!(
        WORKER_API_TIMEOUTS,
        GoServerTimeouts {
            read_header: Duration::from_secs(5),
            read: Duration::from_secs(30),
            write: None,
            idle: Duration::from_secs(60),
        }
    );
    // fleet_server.go:174-181
    assert_eq!(
        FLEET_API_TIMEOUTS,
        GoServerTimeouts {
            read_header: Duration::from_secs(5),
            read: Duration::from_secs(15),
            write: Some(Duration::from_secs(15)),
            idle: Duration::from_secs(60),
        }
    );
}

/// Go always sets `Request.RemoteAddr`: every request carries the peer address.
#[tokio::test(flavor = "multi_thread")]
async fn go_http_every_request_carries_the_peer_address() {
    let (addr, _cancel) = start(SHORT).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET /peer HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    assert_eq!(read_response(&mut s).await.as_deref(), Some("127.0.0.1"));
}

/// ReadHeaderTimeout: a stalled head is cut off at the head deadline, without a reply.
#[tokio::test(flavor = "multi_thread")]
async fn go_http_stalled_head_closes_at_read_header_timeout() {
    let (addr, _cancel) = start(SHORT).await;
    let started = Instant::now();
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"POST /echo HTTP/1.1\r\n").await.unwrap();
    let took = closed_silently_after(&mut s, started, Duration::from_secs(5)).await;
    assert!(
        took >= Duration::from_millis(350) && took < Duration::from_millis(1000),
        "{took:?}"
    );
}

/// ReadTimeout: a stalled body is cut off at the whole-request deadline, counted from
/// the start of the request, not from the end of the head. The head arrives in two
/// parts 700 ms apart, within the head deadline, so a deadline started at the end of
/// the head would close at about 2200 ms instead of 1500 ms.
#[tokio::test(flavor = "multi_thread")]
async fn go_http_stalled_body_closes_at_read_timeout() {
    let (addr, _cancel) = start(GoServerTimeouts {
        read_header: Duration::from_millis(1000),
        read: Duration::from_millis(1500),
        ..SHORT
    })
    .await;
    let started = Instant::now();
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"POST /echo HTTP/1.1\r\nhost: x\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(700)).await;
    s.write_all(b"content-length: 10\r\n\r\nab").await.unwrap();
    let took = closed_after(&mut s, started, Duration::from_secs(5)).await;
    assert!(
        took >= Duration::from_millis(1400) && took < Duration::from_millis(1900),
        "{took:?}"
    );
}

/// Once the body is read, a handler slower than ReadTimeout still answers (Go ignores
/// the deadline in its background read; a deploy is never cut off by it).
#[tokio::test(flavor = "multi_thread")]
async fn go_http_slow_handler_outlives_read_timeout() {
    let (addr, _cancel) = start(GoServerTimeouts {
        write: None,
        ..SHORT
    })
    .await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"POST /slow HTTP/1.1\r\nhost: x\r\ncontent-length: 2\r\n\r\nok")
        .await
        .unwrap();
    assert_eq!(read_response(&mut s).await.as_deref(), Some("ok"));
}

/// IdleTimeout: a kept-alive connection waits longer than the head deadline for its
/// next request, and closes after the idle deadline.
#[tokio::test(flavor = "multi_thread")]
async fn go_http_idle_keep_alive_uses_idle_timeout() {
    let (addr, _cancel) = start(SHORT).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"POST /echo HTTP/1.1\r\nhost: x\r\ncontent-length: 1\r\n\r\na")
        .await
        .unwrap();
    assert_eq!(read_response(&mut s).await.as_deref(), Some("a"));
    // Longer than the head deadline (400 ms), shorter than idle (1600 ms).
    tokio::time::sleep(Duration::from_millis(900)).await;
    s.write_all(b"POST /echo HTTP/1.1\r\nhost: x\r\ncontent-length: 1\r\n\r\nb")
        .await
        .unwrap();
    assert_eq!(read_response(&mut s).await.as_deref(), Some("b"));
    let idle_from = Instant::now();
    let took = closed_after(&mut s, idle_from, Duration::from_secs(5)).await;
    assert!(
        took >= Duration::from_millis(1500) && took < Duration::from_millis(2400),
        "{took:?}"
    );
}

/// WriteTimeout: a response still being written at the write deadline is cut off (Go's
/// writes fail after `WriteTimeout`). The body never ends, so only the deadline can end
/// it, however much the platform's socket buffers take (Windows takes a lot).
#[tokio::test(flavor = "multi_thread")]
async fn go_http_unread_response_stops_at_write_timeout() {
    let (addr, _cancel) = start(SHORT).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET /endless HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    // Read nothing until well past the write deadline (600 ms).
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut chunk = vec![0u8; 1 << 16];
    let res = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match s.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    })
    .await;
    assert!(
        res.is_ok(),
        "the response was still being written 5 s after the write deadline"
    );
}

/// WriteTimeout with a client that reads all the time: the response ends at the write
/// deadline (600 ms after the request was read), not at some later point that only
/// the socket buffers decide.
#[tokio::test(flavor = "multi_thread")]
async fn go_http_read_response_ends_at_the_write_deadline() {
    let (addr, _cancel) = start(SHORT).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET /endless HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    let sent = Instant::now();
    let took = closed_after(&mut s, sent, Duration::from_secs(5)).await;
    assert!(
        took >= Duration::from_millis(500) && took < Duration::from_millis(1000),
        "the response ended {took:?} after the request, not at the 600 ms deadline"
    );
}

/// Shutdown: the listener closes at once on cancel. The server task is awaited before
/// the reconnect, so the check does not depend on a fixed wait.
#[tokio::test(flavor = "multi_thread")]
async fn go_http_cancel_closes_the_listener() {
    let (addr, cancel, server) = start_joinable(SHORT).await;
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("the server did not stop on cancel")
        .unwrap();
    assert!(TcpStream::connect(addr).await.is_err());
}
