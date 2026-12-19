//! Serve an Axum [`Router`] with Go `net/http`'s per-connection deadlines.
//!
//! Go's `http.Server` sets four deadlines on every connection (Go 1.26
//! `net/http/server.go` `(*conn).serve` and `readRequest`):
//!
//! - `ReadHeaderTimeout`: a request head must arrive within this time of the request
//!   starting. The first request starts when the connection is accepted; a later one
//!   when its first byte arrives after an idle wait.
//! - `ReadTimeout`: the whole request, body included, must be read within this time of
//!   the same start. Once the body is read, Go's background read ignores the deadline,
//!   so a slow handler (a deploy that pulls an image) is never cut off by it.
//! - `WriteTimeout`: the response must be written within this time of the request head
//!   being read. Zero means no limit.
//! - `IdleTimeout`: a kept-alive connection may wait this long for its next request.
//!
//! Hyper's own `header_read_timeout` also runs while a kept-alive connection is idle,
//! and hyper has no body or idle deadline, so this module drives the deadlines itself:
//! [`DeadlineIo`] fails a read or write after its deadline (Go closes the connection
//! without a reply on a read timeout), and the service wrapper moves the connection
//! through Go's phases. Every request carries `ConnectInfo<SocketAddr>`, as Go's
//! `Request.RemoteAddr` is always set.

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{Request, Response};
use http_body::{Frame, SizeHint};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, Sleep};
use tokio_util::sync::CancellationToken;
use tower_service::Service;

/// The four `http.Server` deadlines Go sets on a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoServerTimeouts {
    pub read_header: Duration,
    pub read: Duration,
    /// `None` is Go's zero `WriteTimeout`: no limit.
    pub write: Option<Duration>,
    pub idle: Duration,
}

/// The worker API server (Go `listenWorkerAPI`, `worker_api.go:263-270`). No write
/// timeout: a deploy pulls an image and waits for the old container to stop.
pub const WORKER_API_TIMEOUTS: GoServerTimeouts = GoServerTimeouts {
    read_header: Duration::from_secs(5),
    read: Duration::from_secs(30),
    write: None,
    idle: Duration::from_secs(60),
};

/// The Desktop hub's fleet API server (Go `startFleetAPI`, `fleet_server.go:174-181`).
pub const FLEET_API_TIMEOUTS: GoServerTimeouts = GoServerTimeouts {
    read_header: Duration::from_secs(5),
    read: Duration::from_secs(15),
    write: Some(Duration::from_secs(15)),
    idle: Duration::from_secs(60),
};

#[derive(Debug, Clone, Copy)]
enum Phase {
    /// Reading a request head that started at `t0`.
    Head { t0: Instant },
    /// The head is read; the body is still being read until `body_done`.
    Body { t0: Instant, body_done: bool },
    /// Waiting for the next request since `since`.
    Idle { since: Instant },
}

struct Clock {
    t: GoServerTimeouts,
    phase: Mutex<Phase>,
    /// Go sets the write deadline when a request head is read and leaves it until the
    /// next head is read, so it still bounds a response hyper writes after dropping
    /// its body.
    write_by: Mutex<Option<Instant>>,
}

impl Clock {
    fn new(t: GoServerTimeouts) -> Self {
        Self {
            t,
            phase: Mutex::new(Phase::Head { t0: Instant::now() }),
            write_by: Mutex::new(None),
        }
    }

    fn read_deadline(&self) -> Option<Instant> {
        match *self.phase.lock().unwrap() {
            Phase::Head { t0 } => Some(t0 + self.t.read_header),
            Phase::Body {
                t0,
                body_done: false,
                ..
            } => Some(t0 + self.t.read),
            Phase::Body { .. } => None,
            Phase::Idle { since } => Some(since + self.t.idle),
        }
    }

    fn write_deadline(&self) -> Option<Instant> {
        *self.write_by.lock().unwrap()
    }

    /// Bytes arrived: an idle connection starts its next request now.
    fn saw_bytes(&self) {
        let mut p = self.phase.lock().unwrap();
        if let Phase::Idle { .. } = *p {
            *p = Phase::Head { t0: Instant::now() };
        }
    }

    /// The request head is read.
    fn head_read(&self, body_done: bool) {
        let now = Instant::now();
        let mut p = self.phase.lock().unwrap();
        let t0 = match *p {
            Phase::Head { t0 } => t0,
            // A pipelined head already in hyper's buffer starts now.
            _ => now,
        };
        *p = Phase::Body { t0, body_done };
        *self.write_by.lock().unwrap() = self.t.write.map(|w| now + w);
    }

    fn body_read(&self) {
        if let Phase::Body { body_done, .. } = &mut *self.phase.lock().unwrap() {
            *body_done = true;
        }
    }

    fn response_done(&self) {
        let mut p = self.phase.lock().unwrap();
        if let Phase::Body { .. } = *p {
            *p = Phase::Idle {
                since: Instant::now(),
            };
        }
    }
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "i/o timeout")
}

/// A TCP stream whose reads and writes fail after the [`Clock`]'s deadlines.
struct DeadlineIo {
    inner: TcpStream,
    clock: Arc<Clock>,
    read_sleep: Pin<Box<Sleep>>,
    write_sleep: Pin<Box<Sleep>>,
}

impl DeadlineIo {
    fn new(inner: TcpStream, clock: Arc<Clock>) -> Self {
        let far = Instant::now() + Duration::from_secs(86_400);
        Self {
            inner,
            clock,
            read_sleep: Box::pin(tokio::time::sleep_until(far)),
            write_sleep: Box::pin(tokio::time::sleep_until(far)),
        }
    }
}

/// Fail at once when `deadline` has passed; otherwise arm `sleep` so a pending
/// operation wakes, and fails, when it passes.
fn check_deadline(
    sleep: &mut Pin<Box<Sleep>>,
    deadline: Option<Instant>,
    cx: &mut Context<'_>,
) -> Result<(), io::Error> {
    let Some(d) = deadline else {
        return Ok(());
    };
    if Instant::now() >= d {
        return Err(timed_out());
    }
    if sleep.deadline() != d {
        sleep.as_mut().reset(d);
    }
    if sleep.as_mut().poll(cx).is_ready() {
        return Err(timed_out());
    }
    Ok(())
}

impl AsyncRead for DeadlineIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let deadline = this.clock.read_deadline();
        if let Err(e) = check_deadline(&mut this.read_sleep, deadline, cx) {
            return Poll::Ready(Err(e));
        }
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                if buf.filled().len() > before {
                    this.clock.saw_bytes();
                }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

impl AsyncWrite for DeadlineIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let deadline = this.clock.write_deadline();
        if let Err(e) = check_deadline(&mut this.write_sleep, deadline, cx) {
            return Poll::Ready(Err(e));
        }
        Pin::new(&mut this.inner).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // A TCP stream has nothing buffered to flush; Go's deadline bounds writes only.
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// The request body: marks the body read when it ends.
struct ReqBody {
    inner: Incoming,
    clock: Arc<Clock>,
}

impl http_body::Body for ReqBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        let this = self.get_mut();
        let res = Pin::new(&mut this.inner).poll_frame(cx);
        if matches!(res, Poll::Ready(None) | Poll::Ready(Some(Err(_))))
            || http_body::Body::is_end_stream(&this.inner)
        {
            this.clock.body_read();
        }
        res
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// The response body: marks the response done when it ends or hyper drops it.
struct RespBody {
    inner: Body,
    clock: Arc<Clock>,
}

impl http_body::Body for RespBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.get_mut().inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for RespBody {
    fn drop(&mut self) {
        self.clock.response_done();
    }
}

async fn serve_conn(
    stream: TcpStream,
    peer: SocketAddr,
    router: Router,
    timeouts: GoServerTimeouts,
    cancel: CancellationToken,
) {
    let clock = Arc::new(Clock::new(timeouts));
    let io = TokioIo::new(DeadlineIo::new(stream, Arc::clone(&clock)));
    let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
        let clock = Arc::clone(&clock);
        let mut router = router.clone();
        clock.head_read(http_body::Body::is_end_stream(req.body()));
        let (mut parts, inner) = req.into_parts();
        parts.extensions.insert(ConnectInfo(peer));
        let req = Request::from_parts(
            parts,
            ReqBody {
                inner,
                clock: Arc::clone(&clock),
            },
        );
        let fut = router.call(req);
        async move {
            let resp: Response<Body> = match fut.await {
                Ok(r) => r,
                Err(never) => match never {},
            };
            Ok::<_, Infallible>(resp.map(|inner| RespBody { inner, clock }))
        }
    });
    let conn = hyper::server::conn::http1::Builder::new().serve_connection(io, svc);
    tokio::pin!(conn);
    tokio::select! {
        _ = conn.as_mut() => {}
        _ = cancel.cancelled() => {
            // Go `Shutdown`: idle connections close, active ones finish.
            conn.as_mut().graceful_shutdown();
            let _ = conn.await;
        }
    }
}

/// Accept connections on `listener` until `cancel`, serving each with `router` under
/// Go's `timeouts`. Accept errors back off as Go's `(*Server).Serve` does (5 ms,
/// doubling, at most 1 s). On `cancel` the listener closes at once and open
/// connections finish their request, as after Go's `Shutdown`.
pub async fn serve_go_style(
    listener: TcpListener,
    router: Router,
    timeouts: GoServerTimeouts,
    cancel: CancellationToken,
) {
    let mut delay = Duration::ZERO;
    loop {
        let accepted = tokio::select! {
            _ = cancel.cancelled() => return,
            r = listener.accept() => r,
        };
        match accepted {
            Ok((stream, peer)) => {
                delay = Duration::ZERO;
                tokio::spawn(serve_conn(
                    stream,
                    peer,
                    router.clone(),
                    timeouts,
                    cancel.clone(),
                ));
            }
            Err(_) => {
                delay = if delay.is_zero() {
                    Duration::from_millis(5)
                } else {
                    (delay * 2).min(Duration::from_secs(1))
                };
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}
