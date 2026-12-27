//! Checked single-connection Docker engine session (R35).
//!
//! Mirrors Go `internal/enginesession/session.go`:
//! - Dials the resolved target once (refusing proxied TCP targets).
//! - Negotiates the API version via `/_ping`.
//! - Reads `/info` twice on the same connection to confirm a stable daemon ID
//!   (Podman compat returns a random ID on each read, which is treated as no ID).
//! - Handles 401/403/404 `/info` refusal by dialing at most one replacement connection
//!   and verifying `/_ping` without carrying any ID across connections.
//! - Supports `open_pinned` which fails with `SessionError::EngineChanged` if the
//!   daemon identity does not match `want`.

use crate::host::{EndpointTarget, ResolveEnv, check_not_proxied};
use crate::transport::{HttpResponse, PinnedConnection, TransportError};
use bytes::Bytes;
use cashpilot_desktop_app::ContainerError;
use http::{Method, StatusCode};
use serde::Deserialize;
use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const PING_TIMEOUT: Duration = Duration::from_secs(5);
const INFO_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a question still waits for its answer when the app closes. A Docker that is there
/// answers much sooner, so a step that is not over yet can go on to its end.
const LAST_ANSWER: Duration = Duration::from_secs(1);

/// The end of the app, for the questions to Docker. A question changes nothing, so none has to be
/// waited for, and a new connection is one too. The answer to a change is still waited for: Docker
/// carries out what was sent. After a question without an answer, a change goes out only over a new
/// connection, so only to a Docker that answers again.
#[derive(Debug, Clone, Default)]
pub(crate) struct Closing(Arc<OnceLock<CancellationToken>>);

impl Closing {
    /// Only the first call counts.
    pub fn set(&self, app: CancellationToken) {
        let _ = self.0.set(app);
    }

    /// The answer to `question`. `None`: the app closes, and Docker does not answer.
    pub async fn ask<T>(&self, question: impl Future<Output = T>) -> Option<T> {
        let Some(app) = self.0.get() else {
            return Some(question.await);
        };
        let late = async {
            app.cancelled().await;
            tokio::time::sleep(LAST_ANSWER).await;
        };
        tokio::select! {
            biased;
            answer = question => Some(answer),
            () = late => None,
        }
    }

    /// The request `sent`. Only a GET is a question.
    async fn ask_if<T>(
        &self,
        method: &Method,
        sent: impl Future<Output = Result<T, TransportError>>,
    ) -> Result<T, TransportError> {
        match *method {
            Method::GET => self.ask(sent).await.unwrap_or_else(|| Err(no_answer())),
            _ => sent.await,
        }
    }
}

fn no_answer() -> TransportError {
    TransportError::Timeout("the app is closing, and Docker does not answer".to_owned())
}

/// Device and inode identity of a Unix socket file (mirrors Go `engineid.SocketID`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SocketId {
    pub dev: u64,
    pub ino: u64,
}

impl SocketId {
    pub fn is_valid(self) -> bool {
        self.ino != 0
    }
}

#[cfg(unix)]
fn socket_id_for(target: &EndpointTarget) -> Option<SocketId> {
    use std::os::unix::fs::MetadataExt;
    let EndpointTarget::Unix { path } = target else {
        return None;
    };
    let meta = std::fs::metadata(path).ok()?;
    Some(SocketId {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

#[cfg(not(unix))]
fn socket_id_for(_target: &EndpointTarget) -> Option<SocketId> {
    None
}

/// Verified identity of a Docker engine session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineRef {
    pub addr: String,
    pub daemon_id: String,
    pub api_version: String,
    pub socket_id: Option<SocketId>,
}

impl EngineRef {
    /// Whether this ref carries enough identity to verify a pinned session against.
    pub fn is_verifiable(&self) -> bool {
        !self.daemon_id.is_empty()
            || (self.addr.starts_with("unix://") && self.socket_id.is_some_and(SocketId::is_valid))
    }

    /// Whether `self` names the same engine as `want`.
    pub fn same_as(&self, want: &EngineRef) -> bool {
        if self.addr != want.addr {
            return false;
        }
        if !want.daemon_id.is_empty() {
            return self.daemon_id == want.daemon_id;
        }
        self.addr.starts_with("unix://")
            && self.socket_id.is_some_and(SocketId::is_valid)
            && self.socket_id == want.socket_id
    }
}

/// Errors returned when opening or verifying a checked engine session.
#[derive(Debug)]
pub enum SessionError {
    Transport(TransportError),
    EngineChanged(String),
    PingFailed(String),
    InfoFailed(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(e) => write!(f, "{e}"),
            Self::EngineChanged(msg) => write!(f, "engine changed: {msg}"),
            Self::PingFailed(msg) => write!(f, "engine ping failed: {msg}"),
            Self::InfoFailed(msg) => write!(f, "engine info failed: {msg}"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<TransportError> for SessionError {
    fn from(err: TransportError) -> Self {
        Self::Transport(err)
    }
}

/// A verified single-connection Docker engine session.
pub struct EngineSession {
    conn: PinnedConnection,
    engine_ref: EngineRef,
    session_id: String,
    /// Where and how the session was opened, kept for `redial`.
    target: EndpointTarget,
    env: ResolveEnv,
    /// Whether `request` may go on over a new checked connection when the engine closed
    /// this one. A bound removal session never does ([`EngineSession::without_reconnect`]).
    reconnects: bool,
    closing: Closing,
}

impl fmt::Debug for EngineSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineSession")
            .field("session_id", &self.session_id)
            .field("engine_ref", &self.engine_ref)
            .finish()
    }
}

impl EngineSession {
    /// Open a checked session while honoring the caller's cancellation token.
    /// This is used by unbound mutating operations before they have a session
    /// on which the lower-level API helpers can race each request.
    pub(crate) async fn open_cancellable(
        target: &EndpointTarget,
        api_version_override: &str,
        env: &ResolveEnv,
        closing: &Closing,
        cancel: &CancellationToken,
    ) -> Result<Self, ContainerError> {
        if cancel.is_cancelled() {
            return Err(ContainerError::Cancelled);
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(ContainerError::Cancelled),
            result = Self::open_until(target, api_version_override, env, closing) => {
                result.map_err(crate::api::map_session_err)
            }
        }
    }

    /// Open a checked single-connection session against `target`.
    pub async fn open(
        target: &EndpointTarget,
        api_version_override: &str,
        env: &ResolveEnv,
    ) -> Result<Self, SessionError> {
        Self::open_until(target, api_version_override, env, &Closing::default()).await
    }

    /// [`Self::open`] in an app that can close.
    pub(crate) async fn open_until(
        target: &EndpointTarget,
        api_version_override: &str,
        env: &ResolveEnv,
        closing: &Closing,
    ) -> Result<Self, SessionError> {
        let opened = closing.ask(Self::open_now(target, api_version_override, env));
        let mut session = opened.await.unwrap_or_else(|| Err(no_answer().into()))?;
        session.closing = closing.clone();
        Ok(session)
    }

    async fn open_now(
        target: &EndpointTarget,
        api_version_override: &str,
        env: &ResolveEnv,
    ) -> Result<Self, SessionError> {
        check_not_proxied(target, env).map_err(TransportError::Host)?;
        let mut conn = PinnedConnection::connect(target).await?;

        // 1. Ping and negotiate API version.
        let ping_resp = conn
            .request(Method::GET, "/_ping", None, None, &[], PING_TIMEOUT)
            .await?;
        if !ping_resp.status.is_success() {
            conn.close().await;
            return Err(SessionError::PingFailed(format!(
                "/_ping returned {}",
                ping_resp.status
            )));
        }
        let negotiated = if !api_version_override.trim().is_empty() {
            api_version_override.trim().to_owned()
        } else {
            ping_resp
                .headers
                .get("api-version")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .unwrap_or("")
                .to_owned()
        };

        // 2. Read /info twice on the same connection to confirm stable daemon ID.
        let info_path = versioned_path(&negotiated, "/info");
        let mut ids = [String::new(), String::new()];
        let mut info_refused = false;
        for slot in &mut ids {
            let resp = conn
                .request(Method::GET, &info_path, None, None, &[], INFO_TIMEOUT)
                .await?;
            if matches!(
                resp.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
            ) {
                info_refused = true;
                break;
            }
            if !resp.status.is_success() {
                conn.close().await;
                return Err(SessionError::InfoFailed(format!(
                    "/info returned {}",
                    resp.status
                )));
            }
            #[derive(Deserialize)]
            struct InfoId {
                #[serde(default, rename = "ID")]
                id: String,
            }
            let parsed: InfoId = serde_json::from_slice(&resp.body)
                .map_err(|e| SessionError::InfoFailed(format!("invalid /info JSON: {e}")))?;
            *slot = parsed.id;
        }

        let daemon_id = if info_refused {
            // Engine refused /info (e.g. socket-proxy). Verify ping still works;
            // allow at most one replacement connection if the proxy closed after 403/404.
            let ping2 = conn
                .request(Method::GET, "/_ping", None, None, &[], PING_TIMEOUT)
                .await;
            // The SDK's Ping fails on a non-2xx answer too (Go enginesession/session.go:257).
            if let Ok(resp) = &ping2
                && !resp.status.is_success()
            {
                conn.close().await;
                return Err(SessionError::PingFailed(format!(
                    "/_ping after /info was refused returned {}",
                    resp.status
                )));
            }
            if ping2.is_err() {
                conn.close().await;
                conn = PinnedConnection::connect(target).await?;
                let reping = conn
                    .request(Method::GET, "/_ping", None, None, &[], PING_TIMEOUT)
                    .await?;
                if !reping.status.is_success() {
                    conn.close().await;
                    return Err(SessionError::PingFailed(format!(
                        "replacement /_ping returned {}",
                        reping.status
                    )));
                }
            }
            String::new()
        } else if !ids[0].is_empty() && ids[0] == ids[1] {
            ids[0].clone()
        } else {
            // Podman compat gives a random ID on each read; treat as empty.
            String::new()
        };

        let addr = target.display_uri();
        let socket_id = socket_id_for(target);
        let session_id = if daemon_id.is_empty() {
            format!("session:{addr}")
        } else {
            format!("session:{addr}:{daemon_id}")
        };
        Ok(Self {
            conn,
            engine_ref: EngineRef {
                addr,
                daemon_id,
                api_version: negotiated,
                socket_id,
            },
            session_id,
            target: target.clone(),
            env: env.clone(),
            reconnects: true,
            closing: Closing::default(),
        })
    }

    /// Open a session pinned to `want`, failing with `EngineChanged` if the daemon differs.
    pub async fn open_pinned(
        target: &EndpointTarget,
        api_version_override: &str,
        want: &EngineRef,
        env: &ResolveEnv,
    ) -> Result<Self, SessionError> {
        Self::open_pinned_until(target, api_version_override, want, env, &Closing::default()).await
    }

    async fn open_pinned_until(
        target: &EndpointTarget,
        api_version_override: &str,
        want: &EngineRef,
        env: &ResolveEnv,
        closing: &Closing,
    ) -> Result<Self, SessionError> {
        if !want.is_verifiable() {
            return Err(SessionError::EngineChanged(format!(
                "{}: engine ref is not verifiable",
                want.addr
            )));
        }
        let target_addr = target.display_uri();
        if target_addr != want.addr {
            return Err(SessionError::EngineChanged(format!(
                "{target_addr} != {}",
                want.addr
            )));
        }
        let session = Self::open_until(target, api_version_override, env, closing).await?;
        if !session.engine_ref.same_as(want) {
            let got = session.engine_ref.daemon_id.clone();
            session.close().await;
            return Err(SessionError::EngineChanged(format!(
                "{target_addr} reported daemon {got:?}, expected {:?}",
                want.daemon_id
            )));
        }
        Ok(session)
    }

    /// Keep every request of this session on the one connection it was checked on: a
    /// closed connection fails the request and is never replaced. A bound removal needs
    /// exactly one connection (Go `runtime.Bound`, bound.go:10-17; the session's client
    /// fails a redial with `ErrLost`, enginesession/session.go:42-45).
    pub fn without_reconnect(mut self) -> Self {
        self.reconnects = false;
        self
    }

    /// Where it was opened.
    pub fn target(&self) -> &EndpointTarget {
        &self.target
    }

    pub fn engine_ref(&self) -> &EngineRef {
        &self.engine_ref
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Send an API request on this session's single connection with the negotiated API version prefix.
    pub async fn request(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<Bytes>,
        content_type: Option<&str>,
        timeout: Duration,
    ) -> Result<HttpResponse, TransportError> {
        let path = versioned_path(&self.engine_ref.api_version, path_and_query);
        let sent = self.conn.request(
            method.clone(),
            &path,
            body.clone(),
            content_type,
            &[],
            timeout,
        );
        match self.closing.ask_if(&method, sent).await {
            Err(TransportError::Closed(msg)) => {
                self.reopen(msg).await?;
                let kind = method.clone();
                let sent = (self.conn).request(method, &path, body, content_type, &[], timeout);
                self.closing.ask_if(&kind, sent).await
            }
            other => other,
        }
    }

    /// Send a request without a body on the connection the session has now, if `allowed` still
    /// says so right before it goes out ([`PinnedConnection::request_if`]). A closed
    /// connection is an error, never replaced here: nothing was sent, and the caller decides
    /// again before it goes on over the connection that [`EngineSession::reopen`] brings.
    pub async fn request_here(
        &self,
        method: Method,
        path_and_query: &str,
        timeout: Duration,
        allowed: &mut (dyn FnMut() -> bool + Send),
    ) -> Result<HttpResponse, TransportError> {
        let path = versioned_path(&self.engine_ref.api_version, path_and_query);
        self.conn
            .request_if(method, &path, None, None, &[], timeout, allowed)
            .await
    }

    /// The one way a session goes on after `TransportError::Closed`: the engine closed the
    /// connection after its last answer (`Connection: close`), or a request before this one
    /// was cut off, so nothing of this request was sent. Go's pooled client goes on over a
    /// new connection (runtime.go:1486); this goes on over one checked as `redial` checks
    /// it. The caller sends its request once more and returns a second close as is. A
    /// session that does not reconnect fails here.
    pub(crate) async fn reopen(&self, msg: String) -> Result<(), TransportError> {
        if !self.reconnects {
            return Err(TransportError::Closed(msg));
        }
        self.redial().await.map_err(|err| {
            TransportError::Closed(format!(
                "{msg}; no checked connection could replace it: {err}"
            ))
        })
    }

    /// Go on over a new connection to the same engine, checked as `open_pinned` checks
    /// it. `reopen` calls it when the engine closed the pinned connection, which a
    /// request cut off mid-flight also does; Go talks through a pooled client
    /// (runtime.go:1486), so its next request rides a new connection, and this is the
    /// pinned equivalent. An engine that cannot be checked (no stable daemon ID, no socket
    /// identity) is never reopened: `open_pinned` refuses it, since another engine at the
    /// same address could not be told apart from it.
    async fn redial(&self) -> Result<(), SessionError> {
        let fresh = Self::open_pinned_until(
            &self.target,
            &self.engine_ref.api_version,
            &self.engine_ref,
            &self.env,
            &self.closing,
        )
        .await?;
        self.conn.replace_with(fresh.conn).await;
        Ok(())
    }

    /// Send a request and keep at most `limit` bytes of its body (Go `io.LimitReader`);
    /// the rest is read and dropped, so memory stays bounded. A closed connection is
    /// replaced as `request` replaces it.
    pub async fn request_bounded(
        &self,
        method: Method,
        path_and_query: &str,
        timeout: Duration,
        limit: usize,
    ) -> Result<HttpResponse, TransportError> {
        let path = versioned_path(&self.engine_ref.api_version, path_and_query);
        let sent = (self.conn).request_bounded(method.clone(), &path, timeout, limit);
        match self.closing.ask_if(&method, sent).await {
            Err(TransportError::Closed(msg)) => {
                self.reopen(msg).await?;
                let kind = method.clone();
                let sent = self.conn.request_bounded(method, &path, timeout, limit);
                self.closing.ask_if(&kind, sent).await
            }
            other => other,
        }
    }

    /// Send a GET-style request with no body and hand its answer to `sink` piece by
    /// piece as it arrives. Returns the status. A closed connection is replaced as
    /// `request` replaces it; `sink` got nothing by then, since nothing was sent.
    pub async fn request_each_chunk(
        &self,
        method: Method,
        path_and_query: &str,
        timeout: Duration,
        sink: &mut (dyn FnMut(&[u8]) + Send),
    ) -> Result<StatusCode, TransportError> {
        let path = versioned_path(&self.engine_ref.api_version, path_and_query);
        let sent = (self.conn).request_each_chunk(
            method.clone(),
            &path,
            None,
            None,
            &[],
            timeout,
            &mut *sink,
        );
        let (status, _) = match self.closing.ask_if(&method, sent).await {
            Err(TransportError::Closed(msg)) => {
                self.reopen(msg).await?;
                let kind = method.clone();
                let sent =
                    (self.conn).request_each_chunk(method, &path, None, None, &[], timeout, sink);
                self.closing.ask_if(&kind, sent).await?
            }
            other => other?,
        };
        Ok(status)
    }

    /// `request_each_chunk` whose `sink` returns `false` to stop early
    /// ([`PinnedConnection::stream`]). A closed connection is replaced as `request`
    /// replaces it, both here and by the request after an early stop.
    pub async fn stream(
        &self,
        method: Method,
        path_and_query: &str,
        timeout: Duration,
        sink: &mut (dyn FnMut(&[u8]) -> bool + Send),
    ) -> Result<StatusCode, TransportError> {
        let path = versioned_path(&self.engine_ref.api_version, path_and_query);
        let sent = (self.conn).stream(method.clone(), &path, timeout, &mut *sink);
        match self.closing.ask_if(&method, sent).await {
            Err(TransportError::Closed(msg)) => {
                self.reopen(msg).await?;
                let kind = method.clone();
                let sent = self.conn.stream(method, &path, timeout, sink);
                self.closing.ask_if(&kind, sent).await
            }
            other => other,
        }
    }

    pub async fn close(&self) {
        self.conn.close().await;
    }
}

pub(crate) fn versioned_path(api_version: &str, path: &str) -> String {
    if api_version.is_empty() || path == "/_ping" {
        return path.to_owned();
    }
    let ver = api_version.strip_prefix('v').unwrap_or(api_version);
    if path.starts_with('/') {
        format!("/v{ver}{path}")
    } else {
        format!("/v{ver}/{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// The app closes, and Docker stops to answer: before its answer, or in the middle of it. The
    /// change that follows on the same session does not wait for the connection of that question.
    /// It goes out when Docker answers again, and not at all when it does not.
    #[tokio::test]
    async fn a_change_after_a_question_without_an_answer_does_not_wait_for_it() {
        let versions = [
            ("in the middle", true),
            ("in the middle", false),
            ("before", true),
        ];
        for (hangs, back) in versions.into_iter().chain([("before", false)]) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = Arc::clone(&asked);
            let server = tokio::spawn(async move {
                let mut all = tokio::task::JoinSet::new();
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let seen = Arc::clone(&seen);
                    all.spawn(async move {
                        let mut buf = [0; 4096];
                        while let Ok(n @ 1..) = stream.read(&mut buf).await {
                            let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                            let line = text.lines().next().unwrap().to_owned();
                            let hung = seen
                                .lock()
                                .unwrap()
                                .iter()
                                .any(|l: &String| l.contains("/q"));
                            seen.lock().unwrap().push(line.clone());
                            if line.contains("/q") || hung && !back {
                                if hangs != "before" {
                                    let part = "HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\npart";
                                    stream.write_all(part.as_bytes()).await.unwrap();
                                }
                                std::future::pending::<()>().await;
                            }
                            let body = r#"{"ID":"ENGINE-AAA"}"#;
                            let head = "HTTP/1.1 200 OK\r\napi-version: 1.45\r\ncontent-length:";
                            let all = format!("{head} {}\r\n\r\n{body}", body.len());
                            stream.write_all(all.as_bytes()).await.unwrap();
                        }
                    });
                }
            });
            let target = EndpointTarget::Tcp {
                host: "127.0.0.1".to_owned(),
                port,
                base_path: String::new(),
                tls: None,
            };
            let (closing, app) = (Closing::default(), CancellationToken::new());
            closing.set(app.clone());
            let env = ResolveEnv::default();
            let session = EngineSession::open_until(&target, "", &env, &closing).await;
            let session = session.unwrap();
            app.cancel();
            let limit = Duration::from_secs(30);
            let question = session.request(Method::GET, "/q", None, None, limit).await;
            assert!(question.is_err(), "{hangs}");
            let began = std::time::Instant::now();
            let change = session
                .request(Method::POST, "/change", None, None, limit)
                .await;
            let took = began.elapsed();
            assert!(took < Duration::from_secs(3), "{hangs}, {back}: {took:?}");
            assert_eq!(change.is_ok(), back, "{hangs}: {change:?}");
            let sent = asked.lock().unwrap().iter().any(|l| l.contains("POST"));
            assert_eq!(sent, back, "{hangs}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn session_reads_info_twice_and_pins_daemon_id() {
        let info_calls = Arc::new(AtomicUsize::new(0));
        let info_calls_srv = Arc::clone(&info_calls);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let calls = Arc::clone(&info_calls_srv);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            io,
                            service_fn(move |req| {
                                let calls = Arc::clone(&calls);
                                async move {
                                    let path = req.uri().path();
                                    let resp = if path == "/_ping" {
                                        hyper::Response::builder()
                                            .status(StatusCode::OK)
                                            .header("API-Version", "1.45")
                                            .body(Full::new(Bytes::from_static(b"OK")))
                                            .unwrap()
                                    } else if path.ends_with("/info") {
                                        calls.fetch_add(1, Ordering::SeqCst);
                                        hyper::Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::from_static(
                                                br#"{"ID":"ENGINE-AAA"}"#,
                                            )))
                                            .unwrap()
                                    } else {
                                        hyper::Response::builder()
                                            .status(StatusCode::NOT_FOUND)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap()
                                    };
                                    Ok::<_, hyper::Error>(resp)
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        };
        let env = ResolveEnv::default();
        let sess = EngineSession::open(&target, "", &env).await.unwrap();
        assert_eq!(info_calls.load(Ordering::SeqCst), 2);
        assert_eq!(sess.engine_ref().daemon_id, "ENGINE-AAA");
        assert_eq!(sess.engine_ref().api_version, "1.45");

        let pinned = EngineSession::open_pinned(&target, "", sess.engine_ref(), &env)
            .await
            .unwrap();
        assert_eq!(pinned.engine_ref().daemon_id, "ENGINE-AAA");

        let wrong_want = EngineRef {
            addr: target.display_uri(),
            daemon_id: "ENGINE-BBB".to_owned(),
            api_version: "1.45".to_owned(),
            socket_id: None,
        };
        let err = EngineSession::open_pinned(&target, "", &wrong_want, &env)
            .await
            .unwrap_err();
        assert!(matches!(err, SessionError::EngineChanged(_)));
        server.abort();
    }

    #[tokio::test]
    async fn session_ignores_unstable_podman_ids_and_handles_info_403() {
        let counter = Arc::new(AtomicUsize::new(0));
        let counter_srv = Arc::clone(&counter);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let c = Arc::clone(&counter_srv);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            io,
                            service_fn(move |req| {
                                let c = Arc::clone(&c);
                                async move {
                                    let resp = if req.uri().path() == "/_ping" {
                                        hyper::Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::from_static(b"OK")))
                                            .unwrap()
                                    } else {
                                        let n = c.fetch_add(1, Ordering::SeqCst);
                                        let body = format!(r#"{{"ID":"RANDOM-{n}"}}"#);
                                        hyper::Response::builder()
                                            .status(StatusCode::OK)
                                            .body(Full::new(Bytes::from(body)))
                                            .unwrap()
                                    };
                                    Ok::<_, hyper::Error>(resp)
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        };
        let sess = EngineSession::open(&target, "", &ResolveEnv::default())
            .await
            .unwrap();
        assert!(
            sess.engine_ref().daemon_id.is_empty(),
            "unstable Podman-style IDs must produce empty daemon_id"
        );
        server.abort();
    }

    #[tokio::test]
    async fn session_handles_info_403_refusal_cleanly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            io,
                            service_fn(move |req| async move {
                                let resp = if req.uri().path() == "/_ping" {
                                    hyper::Response::builder()
                                        .status(StatusCode::OK)
                                        .header("API-Version", "1.45")
                                        .body(Full::new(Bytes::from_static(b"OK")))
                                        .unwrap()
                                } else {
                                    hyper::Response::builder()
                                        .status(StatusCode::FORBIDDEN)
                                        .body(Full::new(Bytes::from_static(
                                            br#"{"message":"forbidden"}"#,
                                        )))
                                        .unwrap()
                                };
                                Ok::<_, hyper::Error>(resp)
                            }),
                        )
                        .await;
                });
            }
        });

        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        };
        let sess = EngineSession::open(&target, "", &ResolveEnv::default())
            .await
            .unwrap();
        assert!(sess.engine_ref().daemon_id.is_empty());
        assert!(!sess.engine_ref().is_verifiable());
        server.abort();
    }

    /// Go's ping after a refused /info goes through the SDK's Ping, which fails on a
    /// non-2xx answer (enginesession/session.go:255-259): a 500 opens no session.
    #[tokio::test]
    async fn session_fails_when_the_ping_after_a_refused_info_is_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let pings = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let server_pings = pings.clone();

        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let pings = server_pings.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            io,
                            service_fn(move |req| {
                                let pings = pings.clone();
                                async move {
                                    let resp = if req.uri().path() == "/_ping" {
                                        let n =
                                            pings.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                        let status = if n == 0 {
                                            StatusCode::OK
                                        } else {
                                            StatusCode::INTERNAL_SERVER_ERROR
                                        };
                                        hyper::Response::builder()
                                            .status(status)
                                            .header("API-Version", "1.45")
                                            .body(Full::new(Bytes::from_static(b"OK")))
                                            .unwrap()
                                    } else {
                                        hyper::Response::builder()
                                            .status(StatusCode::FORBIDDEN)
                                            .body(Full::new(Bytes::from_static(
                                                br#"{"message":"forbidden"}"#,
                                            )))
                                            .unwrap()
                                    };
                                    Ok::<_, hyper::Error>(resp)
                                }
                            }),
                        )
                        .await;
                });
            }
        });

        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        };
        let Err(err) = EngineSession::open(&target, "", &ResolveEnv::default()).await else {
            panic!("a 500 ping must not open a session");
        };
        assert!(matches!(err, SessionError::PingFailed(_)), "{err}");
        server.abort();
    }

    #[tokio::test]
    async fn engine_session_streams_multiple_chunks_and_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            loop {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    request.extend_from_slice(&chunk[..n]);
                }
                let first = String::from_utf8_lossy(&request);
                let path = first.split_whitespace().nth(1).unwrap_or_default();
                match path {
                    "/_ping" => {
                        stream
                            .write_all(b"HTTP/1.1 200 OK\r\nAPI-Version: 1.45\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nOK")
                            .await
                            .unwrap();
                    }
                    "/v1.45/info" => {
                        stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 23\r\nConnection: keep-alive\r\n\r\n{\"ID\":\"SESSION-STREAM\"}")
                            .await
                            .unwrap();
                    }
                    "/v1.45/logs" => {
                        stream
                            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n3\r\none\r\n3\r\ntwo\r\n0\r\n\r\n")
                            .await
                            .unwrap();
                    }
                    "/v1.45/timeout" => {
                        stream
                            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n3\r\nfoo\r\n")
                            .await
                            .unwrap();
                        std::future::pending::<()>().await;
                    }
                    _ => {
                        stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n")
                            .await
                            .unwrap();
                    }
                }
            }
        });
        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        };
        let session = EngineSession::open(&target, "", &ResolveEnv::default())
            .await
            .unwrap();
        let mut received = Vec::new();
        let status = session
            .stream(Method::GET, "/logs", Duration::from_secs(2), &mut |chunk| {
                received.extend_from_slice(chunk);
                true
            })
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(received, b"onetwo");
        // The clock stops at the first piece and then jumps to the deadline, so the deadline
        // always cuts the body and never the wait for the answer.
        let mut received = Vec::new();
        let error = session
            .stream(
                Method::GET,
                "/timeout",
                Duration::from_secs(60),
                &mut |chunk| {
                    if received.is_empty() {
                        tokio::time::pause();
                    }
                    received.extend_from_slice(chunk);
                    true
                },
            )
            .await
            .unwrap_err();
        assert_eq!(received, b"foo");
        tokio::time::resume();
        assert!(matches!(error, TransportError::Timeout(_)), "{error}");
        session.close().await;
        server.abort();
    }

    #[test]
    fn unix_socket_pin_rejects_swapped_inode() {
        let ref_a = EngineRef {
            addr: "unix:///tmp/podman.sock".to_owned(),
            daemon_id: String::new(),
            api_version: "1.45".to_owned(),
            socket_id: Some(SocketId { dev: 1, ino: 100 }),
        };
        let ref_b = EngineRef {
            socket_id: Some(SocketId { dev: 1, ino: 200 }),
            ..ref_a.clone()
        };
        assert!(ref_a.is_verifiable());
        assert!(ref_a.same_as(&ref_a));
        assert!(!ref_a.same_as(&ref_b));
    }

    /// D15. A bounded read whose unread tail stalls, and an answer that closes the
    /// connection, both leave the pinned connection unusable. Whatever kind of request
    /// comes next goes on over one new checked connection, as Go's pooled client does
    /// (runtime.go:1486), and never reads the stalled tail as its answer. A session that
    /// does not reconnect fails instead, with nothing sent.
    #[tokio::test]
    async fn every_request_kind_goes_on_after_a_cut_tail_and_a_bound_session_does_not() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let conns = Arc::new(AtomicUsize::new(0));
        let conns_srv = Arc::clone(&conns);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                conns_srv.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut req = Vec::new();
                    let mut buf = [0u8; 1024];
                    loop {
                        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                            match stream.read(&mut buf).await {
                                Ok(n) if n > 0 => req.extend_from_slice(&buf[..n]),
                                _ => return,
                            }
                        }
                        let line = String::from_utf8_lossy(&req).into_owned();
                        req.clear();
                        let (head, body) = if line.contains("/info") {
                            ("", r#"{"ID":"ENGINE-AAA"}"#)
                        } else if line.contains("/closing") {
                            ("Connection: close\r\n", "bye")
                        } else {
                            ("", "fresh")
                        };
                        let answer = if line.contains("/stall") {
                            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nstale".to_owned()
                        } else {
                            format!(
                                "HTTP/1.1 200 OK\r\n{head}Content-Length: {}\r\n\r\n{body}",
                                body.len()
                            )
                        };
                        if stream.write_all(answer.as_bytes()).await.is_err()
                            || line.contains("/closing")
                        {
                            return;
                        }
                    }
                });
            }
        });
        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        };
        let long = Duration::from_secs(5);
        for first in ["/stall", "/closing", "/stopped"] {
            for next in ["request", "bounded", "chunks", "stream"] {
                for bound in [false, true] {
                    let open = async || {
                        let sess = EngineSession::open(&target, "1.45", &ResolveEnv::default())
                            .await
                            .unwrap();
                        if bound {
                            sess.without_reconnect()
                        } else {
                            sess
                        }
                    };
                    let mut sess = open().await;
                    if first == "/stopped" {
                        sess.stream(Method::GET, "/stall", long, &mut |_| false)
                            .await
                            .unwrap();
                    } else {
                        let (mut wait, limit) = if first == "/stall" {
                            (Duration::from_millis(100), 5)
                        } else {
                            (long, 3)
                        };
                        // Only the tail is meant to run into the deadline. When a loaded
                        // machine is late with the first bytes, ask again with more time.
                        let kept = loop {
                            match sess.request_bounded(Method::GET, first, wait, limit).await {
                                Err(TransportError::Timeout(_)) if wait < 2 * long => {
                                    wait *= 4;
                                    sess.close().await;
                                    sess = open().await;
                                }
                                other => break other.unwrap(),
                            }
                        };
                        assert_eq!(kept.body.len(), limit);
                    }
                    let before = conns.load(Ordering::SeqCst);
                    let got = match next {
                        "request" => sess
                            .request(Method::GET, "/next", None, None, long)
                            .await
                            .map(|r| r.body.to_vec()),
                        "bounded" => sess
                            .request_bounded(Method::GET, "/next", long, 64)
                            .await
                            .map(|r| r.body.to_vec()),
                        "stream" => {
                            let mut all = Vec::new();
                            sess.stream(Method::GET, "/next", long, &mut |c| {
                                all.extend_from_slice(c);
                                true
                            })
                            .await
                            .map(|_| all)
                        }
                        _ => {
                            let mut all = Vec::new();
                            sess.request_each_chunk(Method::GET, "/next", long, &mut |c| {
                                all.extend_from_slice(c)
                            })
                            .await
                            .map(|_| all)
                        }
                    };
                    let dialled = conns.load(Ordering::SeqCst) - before;
                    let case = format!("{first} then {next}, bound {bound}: {got:?}");
                    if bound {
                        assert!(matches!(got, Err(TransportError::Closed(_))), "{case}");
                        assert_eq!(dialled, 0, "{case}");
                    } else {
                        assert_eq!(got.as_deref().ok(), Some(&b"fresh"[..]), "{case}");
                        assert_eq!(dialled, 1, "{case}");
                    }
                    sess.close().await;
                }
            }
        }
        server.abort();
    }
}
