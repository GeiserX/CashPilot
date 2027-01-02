//! The 8443 TLS 1.3-only fleet listener forwarding only the two box routes.

use std::{
    future::Future,
    io,
    net::{IpAddr, SocketAddr},
    path::Path,
    pin::Pin,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Body,
    http::{Method, Request, Response, StatusCode, header},
    response::IntoResponse,
};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
#[allow(deprecated)]
use rustls::crypto::ring::default_provider;
use rustls::{ServerConfig, server::NoClientAuth, version::TLS13};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::json;
use tokio::{
    net::TcpListener,
    sync::watch,
    task::{JoinHandle, JoinSet},
};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the identity load and TLS setup may take before the fleet port stays
/// closed and the dashboard carries on (app/fleet_tls.py SETUP_TIMEOUT).
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_BACKOFF_INITIAL: Duration = Duration::from_millis(50);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(1);
/// How long a stop waits for in-flight fleet requests before it cuts them off
/// (app/fleet_tls.py:108 GRACEFUL_TIMEOUT, passed to uvicorn at :1105).
const DRAIN_TIMEOUT: Duration = Duration::from_secs(4);

use crate::{
    FLEET_ROUTES, Status, StatusState,
    identity::{Identity, IdentityError, load_identity},
};

/// Build a TLS 1.3-only `ServerConfig` with session tickets disabled, ALPN `http/1.1`,
/// chain `[leaf, identity]`, and no client certificate request.
///
/// It uses the key and chain bytes that `load_identity` checked under the folder
/// lock, so it never reopens the files and always gets one generation of the pair.
pub fn server_config(identity: &Identity) -> Result<ServerConfig, io::Error> {
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_slice_iter(identity.tls_chain_pem())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| io::Error::other(format!("load TLS chain: {e}")))?;

    let key = PrivateKeyDer::from_pem_slice(identity.tls_key_pem().as_bytes())
        .map_err(|e| io::Error::other(format!("load TLS key: {e}")))?;

    #[allow(deprecated)]
    let provider = Arc::new(default_provider());
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])
        .map_err(|e| io::Error::other(format!("TLS 1.3 config: {e}")))?
        .with_client_cert_verifier(Arc::new(NoClientAuth))
        .with_single_cert(certs, key)
        .map_err(|e| io::Error::other(format!("TLS cert/key pair: {e}")))?;

    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    // Disable TLS 1.3 session tickets (matches app/fleet_tls.py `ctx.num_tickets = 0`).
    cfg.send_tls13_tickets = 0;
    Ok(cfg)
}

/// Filter a fleet-port request: only literal `POST /api/workers/heartbeat` and
/// `POST /api/workers/earnings-import` reach `app`. Everything else gets 404.
/// Once `closed` is true, every request gets 503 with `Connection: close`.
pub async fn handle_fleet_request(
    app: Router,
    closed: &AtomicBool,
    req: Request<Body>,
) -> Response<Body> {
    if closed.load(Ordering::Acquire) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONNECTION, "close")],
            Json(json!({"detail": "The fleet port is closed"})),
        )
            .into_response();
    }
    // `req.uri().path()` is the raw, un-decoded wire path, preventing %68eartbeat bypasses.
    let raw_path = req.uri().path();
    if req.method() != Method::POST || !FLEET_ROUTES.contains(&raw_path) {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "Not Found"}))).into_response();
    }
    match app.oneshot(req).await {
        Ok(resp) => resp,
        Err(never) => match never {},
    }
}

pub struct FleetListener {
    status: Arc<RwLock<Status>>,
    closed: Arc<AtomicBool>,
    shutdown_tx: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
    bound_addr: Option<SocketAddr>,
}

impl FleetListener {
    /// Start the fleet listener if `port` is `Some`. Never returns an error that
    /// takes down the dashboard: failures are recorded in `self.status()`.
    pub async fn start(
        data_dir: &Path,
        bind_ip: IpAddr,
        port: Option<u16>,
        dashboard_port: Option<u16>,
        app: Router,
    ) -> Self {
        Self::start_with_timeouts(
            data_dir,
            bind_ip,
            port,
            dashboard_port,
            app,
            HANDSHAKE_TIMEOUT,
            HEADER_READ_TIMEOUT,
        )
        .await
    }

    /// Start the fleet listener with explicit TLS handshake and HTTP header-read timeouts.
    pub async fn start_with_timeouts(
        data_dir: &Path,
        bind_ip: IpAddr,
        port: Option<u16>,
        dashboard_port: Option<u16>,
        app: Router,
        handshake_timeout: Duration,
        header_read_timeout: Duration,
    ) -> Self {
        Self::start_inner(
            data_dir,
            bind_ip,
            port,
            dashboard_port,
            app,
            handshake_timeout,
            header_read_timeout,
            SETUP_TIMEOUT,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_inner(
        data_dir: &Path,
        bind_ip: IpAddr,
        port: Option<u16>,
        dashboard_port: Option<u16>,
        app: Router,
        handshake_timeout: Duration,
        header_read_timeout: Duration,
        setup_timeout: Duration,
    ) -> Self {
        let Some(port) = port else {
            return Self::inactive(Status::off());
        };
        if dashboard_port.is_some_and(|dp| dp == port && port != 0) {
            return Self::inactive(Status {
                state: StatusState::ListenerFailed,
                port: Some(port),
                endpoint_id: None,
                path: None,
                error: Some(format!(
                    "port {port} is already used by the dashboard; set CASHPILOT_FLEET_PORT to another port"
                )),
            });
        }

        let dir_owned = data_dir.to_path_buf();
        // A stalled disk must not hold startup: give up after `setup_timeout` and
        // leave the blocking load to finish on its own, as 3.x does.
        let load = tokio::task::spawn_blocking(move || load_identity(&dir_owned));
        let identity = match tokio::time::timeout(setup_timeout, load).await {
            Ok(Ok(Ok(id))) => id,
            Ok(Ok(Err(err))) => return Self::inactive(status_from_identity_error(port, err)),
            Err(_elapsed) => {
                return Self::inactive(Status {
                    state: StatusState::ListenerFailed,
                    port: Some(port),
                    endpoint_id: None,
                    path: None,
                    error: Some(format!(
                        "its key files and certificate were not ready within {} s",
                        setup_timeout.as_secs_f64()
                    )),
                });
            }
            Ok(Err(err)) => {
                return Self::inactive(Status {
                    state: StatusState::ListenerFailed,
                    port: Some(port),
                    endpoint_id: None,
                    path: None,
                    error: Some(format!("load_identity task failed: {err}")),
                });
            }
        };
        let eid = identity.endpoint_id();

        let tls_cfg = match server_config(&identity) {
            Ok(cfg) => Arc::new(cfg),
            Err(err) => {
                return Self::inactive(Status {
                    state: StatusState::ListenerFailed,
                    port: Some(port),
                    endpoint_id: Some(eid),
                    path: None,
                    error: Some(err.to_string()),
                });
            }
        };

        let addr = SocketAddr::new(bind_ip, port);
        let tcp = match TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(err) => {
                return Self::inactive(Status {
                    state: StatusState::ListenerFailed,
                    port: Some(port),
                    endpoint_id: Some(eid),
                    path: None,
                    error: Some(err.to_string()),
                });
            }
        };
        let bound_addr = tcp.local_addr().unwrap_or(addr);
        let bound_port = bound_addr.port();

        let status = Arc::new(RwLock::new(Status::running(bound_port, eid.clone())));
        let closed = Arc::new(AtomicBool::new(false));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let acceptor = TlsAcceptor::from(tls_cfg);

        log_fleet_port_open(&mut io::stderr(), bound_addr, &eid);

        let closed_task = Arc::clone(&closed);
        let status_task = Arc::clone(&status);
        let task = tokio::spawn(async move {
            let mut accept_backoff = ACCEPT_BACKOFF_INITIAL;
            // Every connection task, so a stop can drain them (app/fleet_tls.py:108).
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    Some(_) = connections.join_next(), if !connections.is_empty() => {}
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accept = tcp.accept() => {
                        let Ok((stream, _peer)) = accept else {
                            // Back off on accept errors (e.g. EMFILE) instead of busy-spinning.
                            tokio::select! {
                                _ = tokio::time::sleep(accept_backoff) => {}
                                res = shutdown_rx.changed() => {
                                    if res.is_err() || *shutdown_rx.borrow() {
                                        break;
                                    }
                                }
                            }
                            accept_backoff = (accept_backoff * 2).min(ACCEPT_BACKOFF_MAX);
                            continue;
                        };
                        accept_backoff = ACCEPT_BACKOFF_INITIAL;
                        let acceptor = acceptor.clone();
                        let app = app.clone();
                        let closed = Arc::clone(&closed_task);
                        connections.spawn(async move {
                            let Ok(Ok(tls_stream)) = tokio::time::timeout(
                                handshake_timeout,
                                acceptor.accept(stream),
                            )
                            .await
                            else {
                                return;
                            };
                            let io = TokioIo::new(tls_stream);
                            let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                                let app = app.clone();
                                let closed = Arc::clone(&closed);
                                async move {
                                    let req = req.map(|body| {
                                        Body::new(IdleBody::new(body, header_read_timeout))
                                    });
                                    Ok::<_, std::convert::Infallible>(
                                        handle_fleet_request(app, &closed, req).await,
                                    )
                                }
                            });
                            let _ = http1::Builder::new()
                                .timer(TokioTimer::new())
                                .header_read_timeout(header_read_timeout)
                                .serve_connection(io, svc)
                                .await;
                        });
                    }
                }
            }
            // Stop accepting at once, then give in-flight requests up to DRAIN_TIMEOUT to
            // finish, as uvicorn's graceful shutdown does in 3.x; cut off what is left.
            drop(tcp);
            closed_task.store(true, Ordering::Release);
            let drain = async { while connections.join_next().await.is_some() {} };
            if tokio::time::timeout(DRAIN_TIMEOUT, drain).await.is_err() {
                connections.shutdown().await;
            }
            if let Ok(mut guard) = status_task.write()
                && guard.state == StatusState::Running
            {
                *guard = Status::off();
            }
        });

        Self {
            status,
            closed,
            shutdown_tx: Some(shutdown_tx),
            task: Some(task),
            bound_addr: Some(bound_addr),
        }
    }

    /// The fleet port of a server whose settings name no usable port: it stays
    /// closed, and the log and the Fleet page say why.
    pub fn failed(error: String) -> Self {
        Self::inactive(Status {
            state: StatusState::ListenerFailed,
            port: None,
            endpoint_id: None,
            path: None,
            error: Some(error),
        })
    }

    fn inactive(status: Status) -> Self {
        log_fleet_port_closed(&mut io::stderr(), &status);
        Self {
            status: Arc::new(RwLock::new(status)),
            closed: Arc::new(AtomicBool::new(true)),
            shutdown_tx: None,
            task: None,
            bound_addr: None,
        }
    }

    pub fn status(&self) -> Status {
        self.status
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    pub fn bound_addr(&self) -> Option<SocketAddr> {
        self.bound_addr
    }

    /// Close the fleet port: refuse new requests, wait up to 4 s for the ones in
    /// flight (app/fleet_tls.py:108), then cut off the rest and return.
    pub async fn stop(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for FleetListener {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
    }
}

/// A request body that fails once no data has arrived for `idle`. The deadline
/// moves forward with every frame, so a slow upload that keeps sending still works.
struct IdleBody {
    inner: hyper::body::Incoming,
    idle: Duration,
    deadline: Pin<Box<tokio::time::Sleep>>,
}

impl IdleBody {
    fn new(inner: hyper::body::Incoming, idle: Duration) -> Self {
        Self {
            inner,
            idle,
            deadline: Box::pin(tokio::time::sleep(idle)),
        }
    }
}

impl hyper::body::Body for IdleBody {
    type Data = hyper::body::Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(frame) => {
                let next = tokio::time::Instant::now() + this.idle;
                this.deadline.as_mut().reset(next);
                Poll::Ready(frame.map(|r| r.map_err(io::Error::other)))
            }
            Poll::Pending => match this.deadline.as_mut().poll(cx) {
                Poll::Ready(()) => Poll::Ready(Some(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "request body stalled",
                )))),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

fn log_fleet_port_open(writer: &mut impl io::Write, bound_addr: SocketAddr, eid: &str) {
    let _ = writeln!(
        writer,
        "Fleet port open: https://{}:{} (TLS 1.3). This UI's key (CASHPILOT_UI_KEY): {}",
        bound_addr.ip(),
        bound_addr.port(),
        eid
    );
}

/// One line saying why the fleet port is not open, with the remedy. The dashboard keeps running.
fn log_fleet_port_closed(writer: &mut impl io::Write, status: &Status) {
    let error = status.error.as_deref().unwrap_or_default();
    let path = status.path.as_deref().unwrap_or_default();
    let never = "CashPilotClub never replaces this file by itself.";
    let _ = match status.state {
        StatusState::Running => Ok(()),
        StatusState::Off => writeln!(writer, "The fleet port is off (CASHPILOT_FLEET_PORT=off)."),
        StatusState::BrokenKey => writeln!(
            writer,
            "The fleet port stays closed: {path} is not a valid identity key ({error}). Restore it from your \
             backup, or delete it and restart to make a new key; with a new key, every box or phone that checks \
             this UI's key must be given the new one. {never}"
        ),
        StatusState::Unreadable => writeln!(
            writer,
            "The fleet port stays closed: cannot read the identity key {path} ({error}). Fix the file's owner \
             or permissions so CashPilotClub can read it, then restart. {never}"
        ),
        StatusState::LooseKey => writeln!(
            writer,
            "The fleet port stays closed: other users can read the identity key {path} ({error}), and \
             CashPilotClub cannot make it private. Run chmod 600 on it, or chown it to the user CashPilotClub \
             runs as, then restart. {never}"
        ),
        StatusState::Unwritable => writeln!(
            writer,
            "The fleet port stays closed: could not write the fleet identity in {path}: {error}"
        ),
        StatusState::ListenerFailed => {
            let port = status.port.map(|p| format!(" {p}")).unwrap_or_default();
            writeln!(
                writer,
                "The fleet port{port} did not open: {error}. The dashboard keeps working on its own port."
            )
        }
    };
}

fn status_from_identity_error(port: u16, err: IdentityError) -> Status {
    match err {
        IdentityError::BrokenKey { path, detail } => Status {
            state: StatusState::BrokenKey,
            port: Some(port),
            endpoint_id: None,
            path: Some(path.display().to_string()),
            error: Some(detail),
        },
        IdentityError::Unreadable { path, detail } => Status {
            state: StatusState::Unreadable,
            port: Some(port),
            endpoint_id: None,
            path: Some(path.display().to_string()),
            error: Some(detail),
        },
        IdentityError::LooseKey { path, detail } => Status {
            state: StatusState::LooseKey,
            port: Some(port),
            endpoint_id: None,
            path: Some(path.display().to_string()),
            error: Some(detail),
        },
        // Its text names the lock file and the remedy.
        err @ IdentityError::LockBusy { .. } => Status {
            state: StatusState::ListenerFailed,
            port: Some(port),
            endpoint_id: None,
            path: None,
            error: Some(err.to_string()),
        },
        IdentityError::Io { path, source } => Status {
            state: StatusState::Unwritable,
            port: Some(port),
            endpoint_id: None,
            path: Some(path.display().to_string()),
            error: Some(source.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    struct BrokenPipeWriter;

    impl io::Write for BrokenPipeWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stalled_identity_load_times_out_and_stays_nonfatal() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join(crate::IDENTITY_KEY_FILE);
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success(), "mkfifo failed");

        let started = std::time::Instant::now();
        let listener = FleetListener::start_inner(
            dir.path(),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            Some(0),
            None,
            Router::new(),
            HANDSHAKE_TIMEOUT,
            HEADER_READ_TIMEOUT,
            Duration::from_millis(300),
        )
        .await;
        let elapsed = started.elapsed();
        let status = listener.status();
        assert_eq!(status.state, StatusState::ListenerFailed);
        assert!(
            status
                .error
                .as_deref()
                .unwrap_or("")
                .contains("not ready within"),
            "unexpected status: {status:?}"
        );
        assert!(listener.bound_addr().is_none());
        assert!(elapsed < Duration::from_secs(5), "start waited {elapsed:?}");

        // Unblock the stuck reader so the runtime can shut down.
        drop(std::fs::OpenOptions::new().write(true).open(&fifo).unwrap());
    }

    #[test]
    fn log_fleet_port_open_ignores_broken_pipe_without_panicking() {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8443);
        let eid = "a".repeat(64);
        let mut broken = BrokenPipeWriter;
        log_fleet_port_open(&mut broken, addr, &eid);

        let mut buf = Vec::new();
        log_fleet_port_open(&mut buf, addr, &eid);
        let line = String::from_utf8(buf).unwrap();
        assert!(line.contains("https://127.0.0.1:8443 (TLS 1.3)"));
        assert!(line.contains(&eid));
    }

    #[test]
    fn a_closed_fleet_port_logs_the_reason_and_the_remedy() {
        let line = |status: &Status| {
            let mut buf = Vec::new();
            log_fleet_port_closed(&mut buf, status);
            String::from_utf8(buf).unwrap()
        };
        let path = std::path::PathBuf::from("/data/.identity_key");
        let detail = || "why".to_owned();
        for (err, remedy) in [
            (
                IdentityError::BrokenKey {
                    path: path.clone(),
                    detail: detail(),
                },
                "Restore it from your backup",
            ),
            (
                IdentityError::Unreadable {
                    path: path.clone(),
                    detail: detail(),
                },
                "Fix the file's owner or permissions",
            ),
            (
                IdentityError::LooseKey {
                    path: path.clone(),
                    detail: detail(),
                },
                "Run chmod 600",
            ),
            (
                IdentityError::Io {
                    path: path.clone(),
                    source: io::Error::other("why"),
                },
                "could not write the fleet identity",
            ),
        ] {
            let text = line(&status_from_identity_error(8443, err));
            assert!(text.contains(remedy), "{text}");
            assert!(
                text.contains("/data/.identity_key") && text.contains("why"),
                "{text}"
            );
            assert_eq!(text.lines().count(), 1, "{text}");
        }

        let busy = status_from_identity_error(
            8443,
            IdentityError::LockBusy {
                path: "/data/.fleet_tls.lock".into(),
                waited: Duration::from_secs(5),
            },
        );
        assert_eq!(busy.state, StatusState::ListenerFailed);
        // The Fleet page shows this text, so it must carry the remedy too.
        let shown = busy.error.as_deref().unwrap();
        for text in [shown, &line(&busy)] {
            assert!(
                text.contains("/data/.fleet_tls.lock")
                    && text.contains("Stop any other CashPilotClub"),
                "{text}"
            );
        }

        let refused = FleetListener::failed("the setting is wrong".into()).status();
        assert_eq!(refused.state, StatusState::ListenerFailed);
        assert_eq!(
            line(&refused),
            "The fleet port did not open: the setting is wrong. The dashboard keeps working on its own port.\n"
        );
        assert!(line(&Status::off()).contains("CASHPILOT_FLEET_PORT=off"));

        log_fleet_port_closed(&mut BrokenPipeWriter, &refused);
    }
}
