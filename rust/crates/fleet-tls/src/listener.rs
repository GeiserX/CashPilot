//! The 8443 TLS 1.3-only fleet listener forwarding only the two box routes.

use std::{
    fs::File,
    io::{self, BufReader, Write as _},
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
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
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_BACKOFF_INITIAL: Duration = Duration::from_millis(50);
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(1);

use crate::{
    FLEET_ROUTES, Status, StatusState,
    identity::{Identity, IdentityError, load_identity},
};

/// Build a TLS 1.3-only `ServerConfig` with session tickets disabled, ALPN `http/1.1`,
/// chain `[leaf, identity]`, and no client certificate request.
pub fn server_config(identity: &Identity) -> Result<ServerConfig, io::Error> {
    let chain_file = File::open(&identity.tls_chain_path)?;
    let certs: Vec<CertificateDer<'static>> =
        CertificateDer::pem_reader_iter(&mut BufReader::new(chain_file))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| io::Error::other(format!("load TLS chain: {e}")))?;

    let key = PrivateKeyDer::from_pem_file(&identity.tls_key_path)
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
        let Some(port) = port else {
            return Self::inactive(Status::off());
        };
        if dashboard_port.is_some_and(|dp| dp == port && port != 0) {
            return Self::inactive(Status {
                state: StatusState::ListenerFailed,
                port: Some(port),
                endpoint_id: None,
                path: None,
                error: Some(format!("port {port} is already used by the dashboard")),
            });
        }

        let dir_owned = data_dir.to_path_buf();
        let identity = match tokio::task::spawn_blocking(move || load_identity(&dir_owned)).await {
            Ok(Ok(id)) => id,
            Ok(Err(err)) => return Self::inactive(status_from_identity_error(port, err)),
            Err(err) => {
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
        let eid_task = eid;
        let task = tokio::spawn(async move {
            let mut accept_backoff = ACCEPT_BACKOFF_INITIAL;
            let mut intentional_stop = false;
            loop {
                tokio::select! {
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            intentional_stop = true;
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
                                        intentional_stop = true;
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
                        tokio::spawn(async move {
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
                                    let req = req.map(Body::new);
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
            closed_task.store(true, Ordering::Release);
            if let Ok(mut guard) = status_task.write()
                && guard.state == StatusState::Running
            {
                *guard = if intentional_stop {
                    Status::off()
                } else {
                    Status {
                        state: StatusState::ListenerFailed,
                        port: Some(bound_port),
                        endpoint_id: Some(eid_task),
                        path: None,
                        error: Some(
                            "the fleet server stopped; restart CashPilotClub to open it again"
                                .into(),
                        ),
                    }
                };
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

    fn inactive(status: Status) -> Self {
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

fn log_fleet_port_open(writer: &mut impl io::Write, bound_addr: SocketAddr, eid: &str) {
    let _ = writeln!(
        writer,
        "Fleet port open: https://{}:{} (TLS 1.3). This UI's key (CASHPILOT_UI_KEY): {}",
        bound_addr.ip(),
        bound_addr.port(),
        eid
    );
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
        IdentityError::LockBusy { path, waited } => Status {
            state: StatusState::ListenerFailed,
            port: Some(port),
            endpoint_id: None,
            path: Some(path.display().to_string()),
            error: Some(format!("lock held over {:.1} s", waited.as_secs_f64())),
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
}
