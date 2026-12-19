//! Minimal async Docker Engine HTTP/1.1 client supporting Unix domain sockets
//! (`unix:///var/run/docker.sock`) and plaintext TCP (`tcp://` / `http://`, explicit port required
//! matching docker-py 7.2.0). `https://` (TLS), `ssh://`, and `npipe://` are explicitly refused as
//! not supported in 4.0 yet.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONTENT_TYPE, HOST};
use http::{HeaderValue, Method, Request, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;

pub const DEFAULT_DOCKER_HOST: &str = "unix:///var/run/docker.sock";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);
/// Extra client wait added to a container's stop timeout (`60 + t`), matching Python's
/// orchestrator stop requests.
pub const STOP_TIMEOUT_BUFFER: Duration = Duration::from_secs(60);
/// Matches Python (`app/owner_migrate.py` `timeout=900`): passed explicitly by the
/// migrator path via `DockerClient::with_stop_timeout(MIGRATOR_STOP_TIMEOUT)`.
pub const MIGRATOR_STOP_TIMEOUT: Duration = Duration::from_secs(900);
/// Upper bound on a single Docker Engine HTTP response body (32 MiB).
pub const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerEndpoint {
    Unix(PathBuf),
    Tcp { host: String, port: u16 },
}

impl DockerEndpoint {
    pub fn parse(raw: &str) -> Result<Self, DockerError> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("unix://") {
            let rest = &trimmed[7..];
            #[cfg(unix)]
            {
                if rest.is_empty() || !rest.starts_with('/') {
                    return Err(DockerError::InvalidEndpoint(
                        "unix socket path must be absolute".into(),
                    ));
                }
                return Ok(Self::Unix(PathBuf::from(rest)));
            }
            #[cfg(not(unix))]
            {
                let _ = rest;
                return Err(DockerError::InvalidEndpoint(
                    "unix sockets are not supported on this platform".into(),
                ));
            }
        }
        if lower.starts_with("https://") {
            return Err(DockerError::InvalidEndpoint(
                "https:// (TLS) Docker hosts are not supported in 4.0 yet".into(),
            ));
        }
        if lower.starts_with("ssh://") {
            return Err(DockerError::InvalidEndpoint(
                "ssh:// Docker hosts are not supported in 4.0 yet".into(),
            ));
        }
        if lower.starts_with("npipe://") {
            return Err(DockerError::InvalidEndpoint(
                "npipe:// Docker hosts are not supported in 4.0 yet".into(),
            ));
        }
        let rest = if lower.starts_with("tcp://") {
            &trimmed[6..]
        } else if lower.starts_with("http://") {
            &trimmed[7..]
        } else {
            return Err(DockerError::InvalidEndpoint(
                "unsupported Docker scheme".into(),
            ));
        };
        // Match docker-py `docker/utils/utils.py:302-303` (`DEFAULT_HTTP_HOST = '127.0.0.1'`):
        // an empty host with an explicit port (e.g. `tcp://:2375`) defaults to `127.0.0.1`.
        let (normalized, explicit_port_probe) = if rest.starts_with(':') {
            (
                format!("http://127.0.0.1{rest}"),
                format!("tcp://127.0.0.1{rest}"),
            )
        } else {
            (format!("http://{rest}"), format!("tcp://{rest}"))
        };
        let url = Url::parse(&normalized)
            .map_err(|_| DockerError::InvalidEndpoint("invalid Docker host URL".into()))?;
        let host = url
            .host_str()
            .ok_or_else(|| DockerError::InvalidEndpoint("missing Docker host".into()))?
            .to_owned();
        // Match docker-py `docker/utils/utils.py:293-297`: tcp:// and http:// require an
        // explicit non-zero port. Probe with non-special tcp:// so an explicit `:80` on
        // http:// is not stripped by `url`.
        let port = url
            .port()
            .or_else(|| Url::parse(&explicit_port_probe).ok().and_then(|u| u.port()))
            .filter(|&p| p > 0)
            .ok_or_else(|| {
                DockerError::InvalidEndpoint(
                    "invalid bind address format: port is required for tcp:// and http:// Docker hosts"
                        .into(),
                )
            })?;
        Ok(Self::Tcp { host, port })
    }
}

#[derive(Debug)]
pub enum DockerError {
    InvalidEndpoint(String),
    Connect(String),
    Protocol(String),
    ResponseTooLarge { limit: usize },
    Timeout,
    NotFound(String),
    Api { status: u16, message: String },
}

impl fmt::Display for DockerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEndpoint(e) => write!(f, "invalid Docker endpoint: {e}"),
            Self::Connect(e) => write!(f, "cannot reach Docker: {e}"),
            Self::Protocol(e) => write!(f, "Docker protocol error: {e}"),
            Self::ResponseTooLarge { limit } => {
                write!(f, "Docker response exceeded {limit} byte limit")
            }
            Self::Timeout => write!(f, "Docker request timed out"),
            Self::NotFound(what) => write!(f, "Docker resource not found: {what}"),
            Self::Api { status, message } => write!(f, "Docker API HTTP {status}: {message}"),
        }
    }
}

impl std::error::Error for DockerError {}

#[derive(Debug, Clone)]
pub struct DockerResponse {
    pub status: u16,
    pub body: Bytes,
}

impl DockerResponse {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[derive(Clone)]
pub struct DockerClient {
    endpoint: DockerEndpoint,
    timeout: Duration,
    stop_timeout: Option<Duration>,
    max_response_bytes: usize,
}

impl DockerClient {
    pub fn new(endpoint: DockerEndpoint) -> Self {
        Self {
            endpoint,
            timeout: DEFAULT_TIMEOUT,
            stop_timeout: None,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_stop_timeout(mut self, stop_timeout: Duration) -> Self {
        self.stop_timeout = Some(stop_timeout);
        self
    }

    pub fn with_max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }

    pub fn endpoint(&self) -> &DockerEndpoint {
        &self.endpoint
    }

    pub fn from_host(raw: &str) -> Result<Self, DockerError> {
        Ok(Self::new(DockerEndpoint::parse(raw)?))
    }

    pub async fn request(
        &self,
        method: Method,
        path_and_query: &str,
        json_body: Option<&Value>,
    ) -> Result<DockerResponse, DockerError> {
        self.request_with_timeout(method, path_and_query, json_body, self.timeout)
            .await
    }

    pub async fn request_with_timeout(
        &self,
        method: Method,
        path_and_query: &str,
        json_body: Option<&Value>,
        req_timeout: Duration,
    ) -> Result<DockerResponse, DockerError> {
        timeout(
            req_timeout,
            self.send_once(method, path_and_query, json_body),
        )
        .await
        .map_err(|_| DockerError::Timeout)?
    }

    async fn read_limited_body(
        body: hyper::body::Incoming,
        limit: usize,
    ) -> Result<Bytes, DockerError> {
        match Limited::new(body, limit).collect().await {
            Ok(collected) => Ok(collected.to_bytes()),
            Err(err) => {
                if err.downcast_ref::<LengthLimitError>().is_some() {
                    Err(DockerError::ResponseTooLarge { limit })
                } else {
                    Err(DockerError::Protocol(err.to_string()))
                }
            }
        }
    }

    async fn send_once(
        &self,
        method: Method,
        path_and_query: &str,
        json_body: Option<&Value>,
    ) -> Result<DockerResponse, DockerError> {
        let uri: Uri = path_and_query
            .parse()
            .map_err(|e: http::uri::InvalidUri| DockerError::Protocol(e.to_string()))?;
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(HOST, HeaderValue::from_static("docker"));
        let payload = if let Some(val) = json_body {
            builder = builder.header(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            Bytes::from(serde_json::to_vec(val).unwrap_or_default())
        } else {
            Bytes::new()
        };
        let req = builder
            .body(Full::new(payload))
            .map_err(|e| DockerError::Protocol(e.to_string()))?;

        let (status, body) = match &self.endpoint {
            #[cfg(unix)]
            DockerEndpoint::Unix(path) => {
                let stream = tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(|e| DockerError::Connect(e.to_string()))?;
                let io = TokioIo::new(stream);
                let (mut sender, conn) = http1::handshake(io)
                    .await
                    .map_err(|e| DockerError::Protocol(e.to_string()))?;
                tokio::spawn(async move {
                    let _ = conn.await;
                });
                let res = sender
                    .send_request(req)
                    .await
                    .map_err(|e| DockerError::Protocol(e.to_string()))?;
                let status = res.status().as_u16();
                let bytes =
                    Self::read_limited_body(res.into_body(), self.max_response_bytes).await?;
                (status, bytes)
            }
            #[cfg(not(unix))]
            DockerEndpoint::Unix(_) => {
                return Err(DockerError::InvalidEndpoint(
                    "unix sockets are not supported on this platform".into(),
                ));
            }
            DockerEndpoint::Tcp { host, port } => {
                let stream = TcpStream::connect(format!("{host}:{port}"))
                    .await
                    .map_err(|e| DockerError::Connect(e.to_string()))?;
                let io = TokioIo::new(stream);
                let (mut sender, conn) = http1::handshake(io)
                    .await
                    .map_err(|e| DockerError::Protocol(e.to_string()))?;
                tokio::spawn(async move {
                    let _ = conn.await;
                });
                let res = sender
                    .send_request(req)
                    .await
                    .map_err(|e| DockerError::Protocol(e.to_string()))?;
                let status = res.status().as_u16();
                let bytes =
                    Self::read_limited_body(res.into_body(), self.max_response_bytes).await?;
                (status, bytes)
            }
        };

        Ok(DockerResponse { status, body })
    }

    fn check_status(resp: DockerResponse, context: &str) -> Result<DockerResponse, DockerError> {
        if (200..=299).contains(&resp.status) {
            return Ok(resp);
        }
        if resp.status == 404 {
            return Err(DockerError::NotFound(context.to_owned()));
        }
        let msg = resp
            .json()
            .get("message")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| resp.text());
        Err(DockerError::Api {
            status: resp.status,
            message: msg,
        })
    }

    pub async fn ping(&self) -> Result<(), DockerError> {
        let resp = self.request(Method::GET, "/_ping", None).await?;
        Self::check_status(resp, "_ping")?;
        Ok(())
    }

    pub async fn list_containers(&self, all: bool) -> Result<Vec<Value>, DockerError> {
        let path = if all {
            "/containers/json?all=1"
        } else {
            "/containers/json"
        };
        let resp = Self::check_status(self.request(Method::GET, path, None).await?, "containers")?;
        Ok(resp.json().as_array().cloned().unwrap_or_default())
    }

    pub async fn inspect_container(&self, id_or_name: &str) -> Result<Value, DockerError> {
        let path = format!("/containers/{id_or_name}/json");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, id_or_name)?;
        Ok(resp.json())
    }

    /// Compute the HTTP client timeout for a container stop request.
    /// Defaults to `60 + t` seconds (matching Python's orchestrator), or at least
    /// `stop_timeout` when configured explicitly (e.g. `MIGRATOR_STOP_TIMEOUT` = 900 s).
    pub fn stop_request_timeout(&self, stop_seconds: Option<u64>) -> Duration {
        let base = Duration::from_secs(
            stop_seconds
                .unwrap_or(0)
                .saturating_add(STOP_TIMEOUT_BUFFER.as_secs()),
        );
        self.stop_timeout.map_or(base, |floor| base.max(floor))
    }

    /// Stop a container. Uses `60 + t` seconds by default (matching Python's orchestrator),
    /// or at least `stop_timeout` when set explicitly via `with_stop_timeout`.
    pub async fn stop_container(
        &self,
        id_or_name: &str,
        stop_seconds: Option<u64>,
    ) -> Result<(), DockerError> {
        let path = match stop_seconds {
            Some(secs) => format!("/containers/{id_or_name}/stop?t={secs}"),
            None => format!("/containers/{id_or_name}/stop"),
        };
        let req_timeout = self.stop_request_timeout(stop_seconds);
        let resp = self
            .request_with_timeout(Method::POST, &path, None, req_timeout)
            .await?;
        if resp.status == 304 || (200..=299).contains(&resp.status) {
            return Ok(());
        }
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    pub async fn remove_container(&self, id_or_name: &str, force: bool) -> Result<(), DockerError> {
        let path = if force {
            format!("/containers/{id_or_name}?force=1")
        } else {
            format!("/containers/{id_or_name}")
        };
        let resp = self.request(Method::DELETE, &path, None).await?;
        if resp.status == 404 || (200..=299).contains(&resp.status) {
            return Ok(());
        }
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    pub async fn create_container(&self, name: &str, body: &Value) -> Result<String, DockerError> {
        let encoded: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("name", name)
            .finish();
        let path = format!("/containers/create?{encoded}");
        let resp = Self::check_status(self.request(Method::POST, &path, Some(body)).await?, name)?;
        Ok(resp
            .json()
            .get("Id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned())
    }

    pub async fn start_container(&self, id_or_name: &str) -> Result<(), DockerError> {
        let path = format!("/containers/{id_or_name}/start");
        let resp = self.request(Method::POST, &path, None).await?;
        if resp.status == 304 || (200..=299).contains(&resp.status) {
            return Ok(());
        }
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    pub async fn list_volumes(&self) -> Result<Vec<Value>, DockerError> {
        let resp = Self::check_status(
            self.request(Method::GET, "/volumes", None).await?,
            "volumes",
        )?;
        Ok(resp
            .json()
            .get("Volumes")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    pub async fn inspect_volume(&self, name: &str) -> Result<Value, DockerError> {
        let path = format!("/volumes/{name}");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, name)?;
        Ok(resp.json())
    }

    pub async fn create_volume(&self, name: &str, labels: &Value) -> Result<Value, DockerError> {
        let body = serde_json::json!({
            "Name": name,
            "Driver": "local",
            "Labels": labels,
        });
        let resp = Self::check_status(
            self.request(Method::POST, "/volumes/create", Some(&body))
                .await?,
            name,
        )?;
        Ok(resp.json())
    }

    pub async fn remove_volume(&self, name: &str) -> Result<(), DockerError> {
        let path = format!("/volumes/{name}");
        let resp = self.request(Method::DELETE, &path, None).await?;
        if resp.status == 404 || (200..=299).contains(&resp.status) {
            return Ok(());
        }
        Self::check_status(resp, name)?;
        Ok(())
    }

    pub async fn list_networks(&self) -> Result<Vec<Value>, DockerError> {
        let resp = Self::check_status(
            self.request(Method::GET, "/networks", None).await?,
            "networks",
        )?;
        Ok(resp.json().as_array().cloned().unwrap_or_default())
    }

    pub async fn inspect_network(&self, name: &str) -> Result<Value, DockerError> {
        let path = format!("/networks/{name}");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, name)?;
        Ok(resp.json())
    }

    pub async fn create_network(&self, body: &Value) -> Result<String, DockerError> {
        let resp = Self::check_status(
            self.request(Method::POST, "/networks/create", Some(body))
                .await?,
            "network",
        )?;
        Ok(resp
            .json()
            .get("Id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned())
    }

    pub async fn remove_network(&self, name: &str) -> Result<(), DockerError> {
        let path = format!("/networks/{name}");
        let resp = self.request(Method::DELETE, &path, None).await?;
        if resp.status == 404 || (200..=299).contains(&resp.status) {
            return Ok(());
        }
        Self::check_status(resp, name)?;
        Ok(())
    }

    pub async fn connect_network(
        &self,
        network: &str,
        container_id: &str,
        endpoint_config: &Value,
    ) -> Result<(), DockerError> {
        let path = format!("/networks/{network}/connect");
        let body = serde_json::json!({
            "Container": container_id,
            "EndpointConfig": endpoint_config,
        });
        Self::check_status(
            self.request(Method::POST, &path, Some(&body)).await?,
            network,
        )?;
        Ok(())
    }

    pub async fn disconnect_network(
        &self,
        network: &str,
        container_id: &str,
        force: bool,
    ) -> Result<(), DockerError> {
        let path = format!("/networks/{network}/disconnect");
        let body = serde_json::json!({
            "Container": container_id,
            "Force": force,
        });
        Self::check_status(
            self.request(Method::POST, &path, Some(&body)).await?,
            network,
        )?;
        Ok(())
    }
}
