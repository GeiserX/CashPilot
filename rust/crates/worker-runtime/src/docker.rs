//! Minimal async Docker Engine HTTP/1.1 client supporting Unix domain sockets
//! (`unix:///var/run/docker.sock`) and plaintext TCP (`tcp://` / `http://`, explicit non-zero port
//! required and no path/query/fragment, matching docker-py 7.2.0). Bare `host:port` values with no
//! scheme, as well as `https://` (TLS), `ssh://`, and `npipe://`, are explicitly refused.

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
/// Default Docker Engine HTTP request timeout (60 s), matching docker-py's `DEFAULT_TIMEOUT_SECONDS`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Matches Python (`app/owner_migrate.py` `timeout=900`): passed explicitly by the
/// migrator path via `DockerClient::with_stop_timeout(MIGRATOR_STOP_TIMEOUT)`.
pub const MIGRATOR_STOP_TIMEOUT: Duration = Duration::from_secs(900);
/// Upper bound on a single Docker Engine HTTP response body (32 MiB).
pub const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// A container wait has no time limit in docker-py (`wait(timeout=None)`); this bound only keeps
/// the timer arithmetic finite.
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(10 * 365 * 86_400);

/// Percent-encode a Docker API path segment, matching docker-py's `urllib.parse.quote(s, safe="/:")`.
fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerEndpoint {
    Unix(PathBuf),
    Tcp { host: String, port: u16 },
}

impl DockerEndpoint {
    /// Parse a `DOCKER_HOST` string into a [`DockerEndpoint`].
    ///
    /// Accepts `unix:///abs/path` (on Unix) and plaintext `tcp://host:port` / `http://host:port`
    /// with an explicit non-zero port and no path, query, or fragment (empty host like `tcp://:2375`
    /// defaults to `127.0.0.1`, matching docker-py). Bare `host:port` values with no scheme are
    /// refused, as are `https://`, `ssh://`, and `npipe://`.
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
        let probe = Url::parse(&explicit_port_probe)
            .map_err(|_| DockerError::InvalidEndpoint("invalid Docker host URL".into()))?;
        if !matches!(probe.path(), "" | "/")
            || probe.query().is_some()
            || probe.fragment().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(DockerError::InvalidEndpoint(
                "invalid Docker host URL: path, query, and fragment are not allowed for tcp:// or http:// Docker hosts"
                    .into(),
            ));
        }
        let host = url
            .host_str()
            .ok_or_else(|| DockerError::InvalidEndpoint("missing Docker host".into()))?
            .to_owned();
        // Match docker-py `docker/utils/utils.py:293-297`: tcp:// and http:// require an
        // explicit non-zero port. Probe with non-special tcp:// so an explicit `:80` on
        // http:// is not stripped by `url`.
        let port = url
            .port()
            .or_else(|| probe.port())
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
    pub fn json(&self) -> Result<Value, DockerError> {
        serde_json::from_slice(&self.body)
            .map_err(|e| DockerError::Protocol(format!("invalid JSON in Docker response: {e}")))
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
            .ok()
            .and_then(|v| {
                v.get("message")
                    .and_then(|m| m.as_str())
                    .map(ToOwned::to_owned)
            })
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
        self.list_containers_with_filters(all, None).await
    }

    pub async fn list_containers_with_filters(
        &self,
        all: bool,
        filters: Option<&Value>,
    ) -> Result<Vec<Value>, DockerError> {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        if all {
            ser.append_pair("all", "1");
        }
        if let Some(f) = filters {
            let encoded = serde_json::to_string(f)
                .map_err(|e| DockerError::Protocol(format!("failed to encode filters: {e}")))?;
            ser.append_pair("filters", &encoded);
        }
        let query = ser.finish();
        let path = if query.is_empty() {
            "/containers/json".to_owned()
        } else {
            format!("/containers/json?{query}")
        };
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, "containers")?;
        match resp.json()? {
            Value::Array(items) => {
                for item in &items {
                    let valid = item
                        .as_object()
                        .and_then(|object| object.get("Id"))
                        .and_then(Value::as_str)
                        .is_some_and(|id| !id.is_empty());
                    if !valid {
                        return Err(DockerError::Protocol(
                            "missing or empty Id in /containers/json response".into(),
                        ));
                    }
                }
                Ok(items)
            }
            _ => Err(DockerError::Protocol(
                "expected JSON array from /containers/json".into(),
            )),
        }
    }

    pub async fn inspect_container(&self, id_or_name: &str) -> Result<Value, DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = format!("/containers/{seg}/json");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, id_or_name)?;
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from container inspect".into(),
            ));
        }
        let valid = value
            .get("Id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty());
        if !valid {
            return Err(DockerError::Protocol(
                "missing or empty Id in container inspect response".into(),
            ));
        }
        Ok(value)
    }

    /// Compute the HTTP client timeout for a container stop request.
    /// Defaults to `self.timeout + t`, or `self.timeout + 10 s` without `t`
    /// (70 s with the default timeout, matching docker-py),
    /// or at least `stop_timeout` when configured explicitly (e.g. `MIGRATOR_STOP_TIMEOUT` = 900 s).
    pub fn stop_request_timeout(&self, stop_seconds: Option<u64>) -> Duration {
        let base = self
            .timeout
            .saturating_add(Duration::from_secs(stop_seconds.unwrap_or(10)));
        self.stop_timeout.map_or(base, |floor| base.max(floor))
    }

    /// Stop a container. Uses `self.timeout + t` by default, or `self.timeout + 10 s` without
    /// `t` (70 s with default timeout, matching docker-py), or at least `stop_timeout` when set
    /// explicitly via `with_stop_timeout`.
    pub async fn stop_container(
        &self,
        id_or_name: &str,
        stop_seconds: Option<u64>,
    ) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = match stop_seconds {
            Some(secs) => format!("/containers/{seg}/stop?t={secs}"),
            None => format!("/containers/{seg}/stop"),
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
        let seg = encode_path_segment(id_or_name);
        let path = if force {
            format!("/containers/{seg}?force=1")
        } else {
            format!("/containers/{seg}")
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
        let value = resp.json()?;
        let id = value
            .get("Id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                DockerError::Protocol("missing or empty Id in /containers/create response".into())
            })?;
        Ok(id.to_owned())
    }

    pub async fn start_container(&self, id_or_name: &str) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = format!("/containers/{seg}/start");
        let resp = self.request(Method::POST, &path, None).await?;
        if resp.status == 304 || (200..=299).contains(&resp.status) {
            return Ok(());
        }
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    /// `GET /volumes?filters=...` (docker-py `volumes(filters=...)`).
    pub async fn list_volumes_with_filters(
        &self,
        filters: &Value,
    ) -> Result<Vec<Value>, DockerError> {
        let encoded = serde_json::to_string(filters)
            .map_err(|e| DockerError::Protocol(format!("failed to encode filters: {e}")))?;
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("filters", &encoded)
            .finish();
        let resp = Self::check_status(
            self.request(Method::GET, &format!("/volumes?{query}"), None)
                .await?,
            "volumes",
        )?;
        let value = resp.json()?;
        let obj = value
            .as_object()
            .ok_or_else(|| DockerError::Protocol("expected JSON object from /volumes".into()))?;
        match obj.get("Volumes") {
            Some(Value::Array(items)) if items.iter().all(Value::is_object) => Ok(items.clone()),
            Some(Value::Null) | None => Ok(Vec::new()),
            Some(_) => Err(DockerError::Protocol(
                "expected Volumes array of objects or null from /volumes".into(),
            )),
        }
    }

    /// `GET /networks?filters=...` (docker-py `networks(filters=...)`).
    pub async fn list_networks_with_filters(
        &self,
        filters: &Value,
    ) -> Result<Vec<Value>, DockerError> {
        let encoded = serde_json::to_string(filters)
            .map_err(|e| DockerError::Protocol(format!("failed to encode filters: {e}")))?;
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("filters", &encoded)
            .finish();
        let resp = Self::check_status(
            self.request(Method::GET, &format!("/networks?{query}"), None)
                .await?,
            "networks",
        )?;
        match resp.json()? {
            Value::Array(items) if items.iter().all(Value::is_object) => Ok(items),
            _ => Err(DockerError::Protocol(
                "expected JSON array of objects from /networks".into(),
            )),
        }
    }

    /// `GET /version`: the daemon's `ApiVersion` (docker-py `version="auto"`).
    pub async fn api_version(&self) -> Result<String, DockerError> {
        let resp = Self::check_status(
            self.request(Method::GET, "/version", None).await?,
            "version",
        )?;
        resp.json()?
            .get("ApiVersion")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| DockerError::Protocol("missing ApiVersion in /version response".into()))
    }

    /// `GET /images/{name}/json`: the image's `Id` (docker-py `images.get(name).id`).
    pub async fn inspect_image_id(&self, name: &str) -> Result<String, DockerError> {
        let seg = encode_path_segment(name);
        let path = format!("/images/{seg}/json");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, name)?;
        resp.json()?
            .get("Id")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned)
            .ok_or_else(|| DockerError::Protocol("missing or empty Id in image inspect".into()))
    }

    /// `POST /containers/{id}/wait`, with no time limit (docker-py `wait()`).
    pub async fn wait_container(&self, id_or_name: &str) -> Result<Value, DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = format!("/containers/{seg}/wait");
        let resp = Self::check_status(
            self.request_with_timeout(Method::POST, &path, None, WAIT_TIMEOUT)
                .await?,
            id_or_name,
        )?;
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from container wait".into(),
            ));
        }
        Ok(value)
    }

    /// `GET /containers/{id}/logs?stdout=1&stderr=1` of a container created without a TTY,
    /// demultiplexed into one stream in arrival order (docker-py `logs(stdout=True, stderr=True)`).
    pub async fn container_logs(&self, id_or_name: &str) -> Result<Vec<u8>, DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path =
            format!("/containers/{seg}/logs?stderr=1&stdout=1&timestamps=0&follow=0&tail=all");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, id_or_name)?;
        demux_logs(&resp.body)
    }

    pub async fn list_volumes(&self) -> Result<Vec<Value>, DockerError> {
        let resp = Self::check_status(
            self.request(Method::GET, "/volumes", None).await?,
            "volumes",
        )?;
        let value = resp.json()?;
        let obj = value
            .as_object()
            .ok_or_else(|| DockerError::Protocol("expected JSON object from /volumes".into()))?;
        match obj.get("Volumes") {
            Some(Value::Array(items)) => Ok(items.clone()),
            Some(Value::Null) | None => Ok(Vec::new()),
            Some(_) => Err(DockerError::Protocol(
                "expected Volumes array or null from /volumes".into(),
            )),
        }
    }

    pub async fn inspect_volume(&self, name: &str) -> Result<Value, DockerError> {
        let seg = encode_path_segment(name);
        let path = format!("/volumes/{seg}");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, name)?;
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from volume inspect".into(),
            ));
        }
        Ok(value)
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
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from /volumes/create".into(),
            ));
        }
        Ok(value)
    }

    /// Remove a container, a volume or a network (`kind`: `containers`, `volumes`, `networks`),
    /// where a missing one is [`DockerError::NotFound`], as docker-py's `remove()` raises it. The
    /// owner migration uses this: an object gone between its inspect and its removal stops the
    /// step. `remove_container`, `remove_volume` and `remove_network` take a missing one as removed.
    pub async fn remove_or_not_found(
        &self,
        kind: &str,
        id_or_name: &str,
        force: bool,
    ) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = if force {
            format!("/{kind}/{seg}?force=1")
        } else {
            format!("/{kind}/{seg}")
        };
        let resp = self.request(Method::DELETE, &path, None).await?;
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    pub async fn remove_volume(&self, name: &str) -> Result<(), DockerError> {
        let seg = encode_path_segment(name);
        let path = format!("/volumes/{seg}");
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
        match resp.json()? {
            Value::Array(items) => Ok(items),
            _ => Err(DockerError::Protocol(
                "expected JSON array from /networks".into(),
            )),
        }
    }

    pub async fn inspect_network(&self, name: &str) -> Result<Value, DockerError> {
        let seg = encode_path_segment(name);
        let path = format!("/networks/{seg}");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, name)?;
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from network inspect".into(),
            ));
        }
        Ok(value)
    }

    pub async fn create_network(&self, body: &Value) -> Result<String, DockerError> {
        let resp = Self::check_status(
            self.request(Method::POST, "/networks/create", Some(body))
                .await?,
            "network",
        )?;
        let value = resp.json()?;
        let id = value
            .get("Id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                DockerError::Protocol("missing or empty Id in /networks/create response".into())
            })?;
        Ok(id.to_owned())
    }

    pub async fn remove_network(&self, name: &str) -> Result<(), DockerError> {
        let seg = encode_path_segment(name);
        let path = format!("/networks/{seg}");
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
        let seg = encode_path_segment(network);
        let path = format!("/networks/{seg}/connect");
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
        let seg = encode_path_segment(network);
        let path = format!("/networks/{seg}/disconnect");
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

/// Join the payloads of Docker's multiplexed log stream (8-byte frame headers: stream type 0, 1 or
/// 2, three zero bytes, big-endian payload length). A malformed or cut frame is an error.
pub fn demux_logs(raw: &[u8]) -> Result<Vec<u8>, DockerError> {
    let mut out = Vec::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        if rest.len() < 8 || rest[0] > 2 || rest[1..4] != [0, 0, 0] {
            return Err(DockerError::Protocol(
                "malformed multiplexed log stream".into(),
            ));
        }
        let len = u32::from_be_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
        let body = rest
            .get(8..8 + len)
            .ok_or_else(|| DockerError::Protocol("truncated multiplexed log frame".into()))?;
        out.extend_from_slice(body);
        rest = &rest[8 + len..];
    }
    Ok(out)
}
