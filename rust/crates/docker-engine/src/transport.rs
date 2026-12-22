//! Low-level Docker Engine HTTP/1.1 transports (R35):
//! - Unix domain sockets (`#[cfg(unix)]`)
//! - Windows named pipes (`#[cfg(windows)]`)
//! - TCP plain HTTP
//! - TCP TLS / mTLS (`rustls` + `ring`)
//! - SSH stdio tunnel (`ssh ... docker system dial-stdio`)

use crate::host::{EndpointTarget, HostError, TlsPaths};
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio_rustls::TlsConnector;

/// Default dial timeout matching Go `enginesession.dialTimeout`.
pub const DIAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Default per-request timeout for short control calls.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Response returned by the Docker Engine HTTP/1.1 transport.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

/// Transport-level error.
#[derive(Debug)]
pub enum TransportError {
    Host(HostError),
    Io(io::Error),
    Http(String),
    Tls(String),
    Timeout(String),
    ConnectionLost(String),
    /// The engine closed the connection after its last answer, so this request was not
    /// sent at all and can go out again on a new connection.
    Closed(String),
    UnsupportedPlatform(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "transport I/O error: {e}"),
            Self::Http(msg) => write!(f, "HTTP error: {msg}"),
            Self::Tls(msg) => write!(f, "TLS error: {msg}"),
            Self::Timeout(msg) => write!(f, "timed out: {msg}"),
            Self::ConnectionLost(msg) => write!(f, "engine connection lost: {msg}"),
            Self::Closed(msg) => write!(f, "engine connection closed: {msg}"),
            Self::UnsupportedPlatform(msg) => write!(f, "unsupported transport on this OS: {msg}"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<io::Error> for TransportError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<HostError> for TransportError {
    fn from(err: HostError) -> Self {
        Self::Host(err)
    }
}

/// Type-erased async byte stream used by all Docker transports.
pub trait AsyncStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncStream for T {}
pub type BoxedStream = Box<dyn AsyncStream>;

/// A single pinned HTTP/1.1 connection to one Docker engine.
///
/// Never redials on its own: once the peer closes the connection, the next request fails
/// with `TransportError::Closed` before anything of it is sent, and `EngineSession` goes on
/// over a new connection, checked to reach the same engine when the engine can be checked.
pub struct PinnedConnection {
    sender: Mutex<Option<http1::SendRequest<Full<Bytes>>>>,
    host_header: String,
    base_path: String,
    driver_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl fmt::Debug for PinnedConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinnedConnection")
            .field("host_header", &self.host_header)
            .field("base_path", &self.base_path)
            .finish()
    }
}

impl PinnedConnection {
    /// Dial `target` once and perform the HTTP/1.1 client handshake on that stream.
    pub async fn connect(target: &EndpointTarget) -> Result<Self, TransportError> {
        let stream = tokio::time::timeout(DIAL_TIMEOUT, dial_target(target))
            .await
            .map_err(|_| {
                TransportError::Timeout(format!(
                    "dialing {} exceeded {:?}",
                    target.display_uri(),
                    DIAL_TIMEOUT
                ))
            })??;
        let (host_header, base_path) = match target {
            EndpointTarget::Tcp {
                host,
                port,
                base_path,
                ..
            } => (format!("{host}:{port}"), base_path.clone()),
            _ => ("docker".to_owned(), String::new()),
        };
        Self::from_stream(stream, host_header, base_path).await
    }

    /// Wrap an already-connected stream (useful in tests).
    pub async fn from_stream(
        stream: BoxedStream,
        host_header: String,
        base_path: String,
    ) -> Result<Self, TransportError> {
        let io = TokioIo::new(stream);
        let (sender, conn) = http1::handshake(io)
            .await
            .map_err(|e| TransportError::Http(format!("http1 handshake: {e}")))?;
        let driver = tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(Self {
            sender: Mutex::new(Some(sender)),
            host_header,
            base_path,
            driver_task: Mutex::new(Some(driver)),
        })
    }

    /// Send one HTTP/1.1 request over this exact connection.
    pub async fn request(
        &self,
        method: Method,
        path_and_query: &str,
        body: Option<Bytes>,
        content_type: Option<&str>,
        extra_headers: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<HttpResponse, TransportError> {
        let full_path = if self.base_path.is_empty() {
            path_and_query.to_owned()
        } else {
            format!("{}{}", self.base_path, path_and_query)
        };

        let mut builder = Request::builder()
            .method(method)
            .uri(&full_path)
            .header(http::header::HOST, &self.host_header)
            .header(http::header::USER_AGENT, "cashpilot-docker-engine/0.1");
        if let Some(ct) = content_type {
            builder = builder.header(http::header::CONTENT_TYPE, ct);
        }
        for &(k, v) in extra_headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| TransportError::Http(format!("invalid header name {k:?}: {e}")))?;
            let val = HeaderValue::from_str(v)
                .map_err(|e| TransportError::Http(format!("invalid header value: {e}")))?;
            builder = builder.header(name, val);
        }

        let req = builder
            .body(Full::new(body.unwrap_or_default()))
            .map_err(|e| TransportError::Http(format!("build request: {e}")))?;

        // One deadline for the whole request: waiting for the connection, the headers and
        // the body share it, as Go's per-call context does.
        let deadline = tokio::time::Instant::now() + timeout;
        let mut guard = tokio::time::timeout_at(deadline, self.sender.lock())
            .await
            .map_err(|_| {
                TransportError::Timeout(format!("waiting for connection on {full_path}"))
            })?;
        let Some(sender) = guard.as_mut() else {
            return Err(TransportError::ConnectionLost(
                "connection already closed".to_owned(),
            ));
        };

        tokio::time::timeout_at(deadline, sender.ready())
            .await
            .map_err(|_| TransportError::Timeout(format!("waiting for connection on {full_path}")))?
            .map_err(|e| TransportError::Closed(format!("connection closed: {e}")))?;

        let resp = tokio::time::timeout_at(deadline, sender.send_request(req))
            .await
            .map_err(|_| TransportError::Timeout(format!("request {full_path} timed out")))?
            .map_err(|e| TransportError::ConnectionLost(format!("send_request failed: {e}")))?;

        let status = resp.status();
        let headers = resp.headers().clone();
        let collected = tokio::time::timeout_at(deadline, resp.into_body().collect())
            .await
            .map_err(|_| TransportError::Timeout(format!("reading body for {full_path}")))?
            .map_err(|e| TransportError::Http(format!("read response body: {e}")))?;

        Ok(HttpResponse {
            status,
            headers,
            body: collected.to_bytes(),
        })
    }

    /// Carry on over `fresh` in place of this connection, which is closed. The caller
    /// opens `fresh` to the same engine (`EngineSession::redial`).
    pub(crate) async fn replace_with(&self, fresh: PinnedConnection) {
        let mut sender = self.sender.lock().await;
        let mut driver = self.driver_task.lock().await;
        if let Some(old) = driver.take() {
            old.abort();
        }
        *sender = fresh.sender.into_inner();
        *driver = fresh.driver_task.into_inner();
    }

    /// Close this pinned connection so all subsequent requests fail with `ConnectionLost`.
    pub async fn close(&self) {
        let mut sender = self.sender.lock().await;
        *sender = None;
        if let Some(handle) = self.driver_task.lock().await.take() {
            handle.abort();
        }
    }
}

/// Dial an `EndpointTarget` and return a `BoxedStream`.
pub async fn dial_target(target: &EndpointTarget) -> Result<BoxedStream, TransportError> {
    match target {
        EndpointTarget::Unix { path } => dial_unix(path).await,
        EndpointTarget::Npipe { pipe_name } => dial_npipe(pipe_name).await,
        EndpointTarget::Tcp {
            host, port, tls, ..
        } => {
            let tcp = TcpStream::connect((host.as_str(), *port)).await?;
            match tls {
                None => Ok(Box::new(tcp)),
                Some(tls_paths) => {
                    let config = build_rustls_config(tls_paths)?;
                    let connector = TlsConnector::from(Arc::new(config));
                    let server_name = ServerName::try_from(host.clone()).map_err(|e| {
                        TransportError::Tls(format!("invalid TLS server name {host:?}: {e}"))
                    })?;
                    let tls_stream = connector
                        .connect(server_name, tcp)
                        .await
                        .map_err(|e| TransportError::Tls(format!("TLS handshake failed: {e}")))?;
                    Ok(Box::new(tls_stream))
                }
            }
        }
        EndpointTarget::Ssh {
            user, host, port, ..
        } => dial_ssh(user.as_deref(), host, *port).await,
    }
}

#[cfg(unix)]
async fn dial_unix(path: &std::path::Path) -> Result<BoxedStream, TransportError> {
    let stream = tokio::net::UnixStream::connect(path).await?;
    Ok(Box::new(stream))
}

#[cfg(not(unix))]
async fn dial_unix(path: &std::path::Path) -> Result<BoxedStream, TransportError> {
    Err(TransportError::UnsupportedPlatform(format!(
        "Unix sockets are not supported on this OS ({})",
        path.display()
    )))
}

#[cfg(windows)]
async fn dial_npipe(pipe_name: &str) -> Result<BoxedStream, TransportError> {
    use tokio::net::windows::named_pipe::ClientOptions;
    const ERROR_PIPE_BUSY: i32 = 231;

    let deadline = tokio::time::Instant::now() + DIAL_TIMEOUT;
    loop {
        match ClientOptions::new().open(pipe_name) {
            Ok(client) => return Ok(Box::new(client)),
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(TransportError::Timeout(format!(
                        "named pipe {pipe_name} remained busy"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => return Err(TransportError::Io(err)),
        }
    }
}

#[cfg(not(windows))]
async fn dial_npipe(pipe_name: &str) -> Result<BoxedStream, TransportError> {
    Err(TransportError::UnsupportedPlatform(format!(
        "Windows named pipes are only supported on Windows ({pipe_name})"
    )))
}

/// Dial a remote Docker daemon over SSH using `docker system dial-stdio`.
async fn dial_ssh(
    user: Option<&str>,
    host: &str,
    port: Option<u16>,
) -> Result<BoxedStream, TransportError> {
    let mut cmd = Command::new("ssh");
    cmd.args(crate::host::ssh_command_args(user, host, port))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());

    let mut child = cmd.spawn().map_err(|e| {
        TransportError::Io(io::Error::new(
            e.kind(),
            format!("failed to spawn ssh tunnel: {e}"),
        ))
    })?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| TransportError::Http("ssh child missing stdin".to_owned()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| TransportError::Http("ssh child missing stdout".to_owned()))?;
    Ok(Box::new(SshStdioStream {
        child,
        stdin,
        stdout,
    }))
}

/// Wraps an `ssh ... docker system dial-stdio` child process as an `AsyncRead + AsyncWrite` stream.
pub struct SshStdioStream {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

impl Drop for SshStdioStream {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

impl AsyncRead for SshStdioStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl AsyncWrite for SshStdioStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

/// Build a `rustls::ClientConfig` from `TlsPaths` using the `ring` crypto provider.
/// Never logs or includes key material in error messages.
#[allow(deprecated)]
pub fn build_rustls_config(paths: &TlsPaths) -> Result<ClientConfig, TransportError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| TransportError::Tls(format!("TLS protocol setup failed: {e}")))?;

    let with_verifier = if paths.skip_verify {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(SkipServerCertVerifier))
    } else {
        let mut roots = RootCertStore::empty();
        if let Some(ca_path) = &paths.ca {
            let ca_bytes = std::fs::read(ca_path)
                .map_err(|e| TransportError::Tls(format!("failed to read CA file: {e}")))?;
            let mut reader = io::Cursor::new(ca_bytes);
            let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut reader)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| TransportError::Tls(format!("failed to parse CA PEM: {e}")))?;
            if certs.is_empty() {
                return Err(TransportError::Tls(
                    "CA file holds no certificate".to_owned(),
                ));
            }
            for cert in certs {
                roots
                    .add(cert)
                    .map_err(|e| TransportError::Tls(format!("invalid CA certificate: {e}")))?;
            }
        } else {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        builder.with_root_certificates(roots)
    };

    let cfg = match (&paths.cert, &paths.key) {
        (Some(cert_path), Some(key_path)) => {
            let cert_bytes = std::fs::read(cert_path)
                .map_err(|e| TransportError::Tls(format!("failed to read client cert: {e}")))?;
            let mut cert_reader = io::Cursor::new(cert_bytes);
            let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| {
                    TransportError::Tls(format!("failed to parse client cert PEM: {e}"))
                })?;
            let key_bytes = std::fs::read(key_path)
                .map_err(|e| TransportError::Tls(format!("failed to read client key: {e}")))?;
            let mut key_reader = io::Cursor::new(key_bytes);
            let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)
                .map_err(|_| TransportError::Tls("failed to parse client private key".to_owned()))?
                .ok_or_else(|| {
                    TransportError::Tls("client key file holds no private key".to_owned())
                })?;
            with_verifier
                .with_client_auth_cert(certs, key)
                .map_err(|_| {
                    TransportError::Tls("client certificate/key pair rejected".to_owned())
                })?
        }
        _ => with_verifier.with_no_client_auth(),
    };

    Ok(cfg)
}

#[derive(Debug)]
struct SkipServerCertVerifier;

impl ServerCertVerifier for SkipServerCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    #[allow(deprecated)]
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;
    use hyper::service::service_fn;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn tcp_plain_http_roundtrip_and_close_prevents_redial() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let io = TokioIo::new(stream);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    io,
                    service_fn(|_req| async {
                        Ok::<_, hyper::Error>(
                            hyper::Response::builder()
                                .status(StatusCode::OK)
                                .header("API-Version", "1.45")
                                .body(Full::new(Bytes::from_static(b"OK")))
                                .unwrap(),
                        )
                    }),
                )
                .await;
        });

        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        };
        let conn = PinnedConnection::connect(&target).await.unwrap();
        let resp = conn
            .request(
                Method::GET,
                "/_ping",
                None,
                None,
                &[],
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.body.as_ref(), b"OK");

        conn.close().await;
        let err = conn
            .request(
                Method::GET,
                "/_ping",
                None,
                None,
                &[],
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, TransportError::ConnectionLost(_)));
        server.abort();
    }

    /// One deadline covers headers and body together, as Go's per-call context does:
    /// headers at ~0.7 s and the body ~0.7 s later miss a 1 s request deadline.
    #[tokio::test]
    async fn request_deadline_covers_headers_and_body_together() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Read the whole request (a GET has no body) before answering.
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    return;
                }
                req.extend_from_slice(&buf[..n]);
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n")
                .await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_millis(700)).await;
            let _ = stream.write_all(b"OK").await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: None,
        };
        let conn = PinnedConnection::connect(&target).await.unwrap();
        let err = conn
            .request(
                Method::GET,
                "/_ping",
                None,
                None,
                &[],
                Duration::from_secs(1),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, TransportError::Timeout(_)), "{err}");
        conn.close().await;
        server.abort();
    }

    #[tokio::test]
    async fn tcp_tls_roundtrip_with_ephemeral_cert() {
        let cert = rcgen::generate_simple_self_signed(vec![
            "127.0.0.1".to_owned(),
            "localhost".to_owned(),
        ])
        .unwrap();
        let cert_pem = cert.cert.pem();
        let key_pem = cert.key_pair.serialize_pem();

        let tmp = tempfile::tempdir().unwrap();
        let ca_path = tmp.path().join("ca.pem");
        std::fs::write(&ca_path, &cert_pem).unwrap();

        let mut cert_reader = io::Cursor::new(cert_pem.as_bytes());
        let server_certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut key_reader = io::Cursor::new(key_pem.as_bytes());
        let server_key = rustls_pemfile::private_key(&mut key_reader)
            .unwrap()
            .unwrap();

        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(server_certs, server_key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let tls_stream = acceptor.accept(stream).await.unwrap();
            let io = TokioIo::new(tls_stream);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    io,
                    service_fn(|_req| async {
                        Ok::<_, hyper::Error>(
                            hyper::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(b"TLS-OK")))
                                .unwrap(),
                        )
                    }),
                )
                .await;
        });

        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: Some(TlsPaths {
                ca: Some(ca_path),
                cert: None,
                key: None,
                skip_verify: false,
            }),
        };
        let conn = PinnedConnection::connect(&target).await.unwrap();
        let resp = conn
            .request(
                Method::GET,
                "/_ping",
                None,
                None,
                &[],
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.body.as_ref(), b"TLS-OK");
        server.abort();
    }

    #[tokio::test]
    async fn tcp_tls_rejects_cert_signed_by_untrusted_ca() {
        let server_cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        let other_ca = rcgen::generate_simple_self_signed(vec!["other-ca".to_owned()]).unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let wrong_ca_path = tmp.path().join("wrong-ca.pem");
        std::fs::write(&wrong_ca_path, other_ca.cert.pem()).unwrap();

        let server_cert_pem = server_cert.cert.pem();
        let server_key_pem = server_cert.key_pair.serialize_pem();
        let mut cert_reader = io::Cursor::new(server_cert_pem.as_bytes());
        let server_certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut cert_reader)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut key_reader = io::Cursor::new(server_key_pem.as_bytes());
        let server_key = rustls_pemfile::private_key(&mut key_reader)
            .unwrap()
            .unwrap();

        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(server_certs, server_key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let _ = acceptor.accept(stream).await;
            }
        });

        let target = EndpointTarget::Tcp {
            host: "127.0.0.1".to_owned(),
            port: addr.port(),
            base_path: String::new(),
            tls: Some(TlsPaths {
                ca: Some(wrong_ca_path),
                cert: None,
                key: None,
                skip_verify: false,
            }),
        };
        let err = PinnedConnection::connect(&target).await.unwrap_err();
        assert!(
            matches!(err, TransportError::Tls(_)),
            "expected TLS rejection for wrong CA, got {err:?}"
        );
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let sock_path = tmp.path().join("docker.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let io = TokioIo::new(stream);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    io,
                    service_fn(|_req| async {
                        Ok::<_, hyper::Error>(
                            hyper::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(b"UNIX-OK")))
                                .unwrap(),
                        )
                    }),
                )
                .await;
        });

        let target = EndpointTarget::Unix { path: sock_path };
        let conn = PinnedConnection::connect(&target).await.unwrap();
        let resp = conn
            .request(
                Method::GET,
                "/_ping",
                None,
                None,
                &[],
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.body.as_ref(), b"UNIX-OK");
        server.abort();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_named_pipe_roundtrip() {
        use tokio::net::windows::named_pipe::ServerOptions;

        let pipe_name = format!(r"\\.\pipe\cashpilot-test-{}", std::process::id());
        let pipe_server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&pipe_name)
            .unwrap();

        let server = tokio::spawn(async move {
            pipe_server.connect().await.unwrap();
            let io = TokioIo::new(pipe_server);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    io,
                    service_fn(|_req| async {
                        Ok::<_, hyper::Error>(
                            hyper::Response::builder()
                                .status(StatusCode::OK)
                                .body(Full::new(Bytes::from_static(b"NPIPE-OK")))
                                .unwrap(),
                        )
                    }),
                )
                .await;
        });

        let target = EndpointTarget::Npipe { pipe_name };
        let conn = PinnedConnection::connect(&target).await.unwrap();
        let resp = conn
            .request(
                Method::GET,
                "/_ping",
                None,
                None,
                &[],
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        assert_eq!(resp.body.as_ref(), b"NPIPE-OK");
        server.abort();
    }
}
