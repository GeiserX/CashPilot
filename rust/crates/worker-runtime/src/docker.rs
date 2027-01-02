//! Minimal async Docker Engine HTTP/1.1 client supporting Unix domain sockets
//! (`unix:///var/run/docker.sock`) and plaintext TCP (`tcp://` / `http://`, explicit non-zero port
//! required and no path/query/fragment, matching docker-py 7.2.0). Bare `host:port` values with no
//! scheme, as well as `https://` (TLS), `ssh://`, and `npipe://`, are explicitly refused.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONNECTION, CONTENT_TYPE, HOST, UPGRADE};
use http::{HeaderValue, Method, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;

use cashpilot_desktop_instances::InstanceId;
use cashpilot_socket_policy::BROWSER_VIEWER_COMMAND;

use crate::viewer::ExecStream;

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

#[derive(Debug, Clone)]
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

/// Keeps the browser's system call filter, its label and its viewer command away from every
/// other container. The socket proxy allows them and cannot tell which image they are for.
fn refuse_browser_rights(path: &str, body: &Value) -> Result<(), DockerError> {
    let refused = |why: String| Err(DockerError::Protocol(why));
    let field = |name: &str| {
        cashpilot_browser_runtime::docker_field(body, name)
            .map_err(|err| DockerError::Protocol(err.to_string()))
    };
    let path = path.split('?').next().unwrap_or(path);
    if path.ends_with("/containers/create") {
        if let Err(err) = cashpilot_browser_runtime::refuse_browser_profile(body) {
            return refused(err.to_string());
        }
        let label = cashpilot_browser_runtime::LABEL_BROWSER;
        if field("Labels")?.is_some_and(|labels| labels.get(label).is_some()) {
            return refused(format!("only a browser gets the label {label}"));
        }
    }
    if path.ends_with("/exec") {
        let viewer = BROWSER_VIEWER_COMMAND[0]
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let words = match field("Cmd")? {
            Some(Value::Array(words)) => words.iter().filter_map(Value::as_str).collect(),
            other => Vec::from_iter(other.and_then(Value::as_str)),
        };
        if words.iter().any(|word| word.contains(viewer)) {
            return refused("only a browser's viewer runs the viewer command".into());
        }
    }
    Ok(())
}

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
        // Every JSON request passes here. Only `create_browser` and `browser_viewer` go round it.
        if method == Method::POST
            && let Some(body) = json_body
        {
            refuse_browser_rights(path_and_query, body)?;
        }
        let (payload, content_type) = if let Some(val) = json_body {
            (
                Bytes::from(serde_json::to_vec(val).unwrap_or_default()),
                Some("application/json"),
            )
        } else {
            (Bytes::new(), None)
        };
        self.send_raw_once(method, path_and_query, payload, content_type)
            .await
    }

    async fn send_raw_once(
        &self,
        method: Method,
        path_and_query: &str,
        payload: Bytes,
        content_type: Option<&str>,
    ) -> Result<DockerResponse, DockerError> {
        let uri: Uri = path_and_query
            .parse()
            .map_err(|e: http::uri::InvalidUri| DockerError::Protocol(e.to_string()))?;
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(HOST, HeaderValue::from_static("docker"));
        if let Some(ct) = content_type {
            let val =
                HeaderValue::from_str(ct).map_err(|e| DockerError::Protocol(e.to_string()))?;
            builder = builder.header(CONTENT_TYPE, val);
        }
        let req = builder
            .body(Full::new(payload))
            .map_err(|e| DockerError::Protocol(e.to_string()))?;

        let res = self.send(req).await?;
        let status = res.status().as_u16();
        let body = Self::read_limited_body(res.into_body(), self.max_response_bytes).await?;
        Ok(DockerResponse { status, body })
    }

    /// Send one request on its own connection and return the answer with its body unread. The
    /// connection stays usable after an answer that upgrades it.
    async fn send(
        &self,
        req: Request<Full<Bytes>>,
    ) -> Result<Response<hyper::body::Incoming>, DockerError> {
        match &self.endpoint {
            #[cfg(unix)]
            DockerEndpoint::Unix(path) => {
                let stream = tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(|e| DockerError::Connect(e.to_string()))?;
                Self::send_on(stream, req).await
            }
            #[cfg(not(unix))]
            DockerEndpoint::Unix(_) => Err(DockerError::InvalidEndpoint(
                "unix sockets are not supported on this platform".into(),
            )),
            DockerEndpoint::Tcp { host, port } => {
                let stream = TcpStream::connect(format!("{host}:{port}"))
                    .await
                    .map_err(|e| DockerError::Connect(e.to_string()))?;
                Self::send_on(stream, req).await
            }
        }
    }

    async fn send_on<S>(
        stream: S,
        req: Request<Full<Bytes>>,
    ) -> Result<Response<hyper::body::Incoming>, DockerError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sender, conn) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| DockerError::Protocol(e.to_string()))?;
        tokio::spawn(async move {
            let _ = conn.with_upgrades().await;
        });
        sender
            .send_request(req)
            .await
            .map_err(|e| DockerError::Protocol(e.to_string()))
    }

    /// Connect to the display of a running browser. The only exec that may run the viewer
    /// command, so it takes the browser's id and looks at the container itself.
    pub async fn browser_viewer(&self, id: &InstanceId) -> Result<ExecStream, DockerError> {
        let name = cashpilot_browser_runtime::container_name(id);
        let container = self.inspect_container(&name).await?;
        let config = &container["Config"];
        let labels = &config["Labels"];
        let ours = labels["cashpilot.deployed-by"] == "worker"
            && labels[cashpilot_browser_runtime::LABEL_BROWSER] == id.as_str()
            && config["User"] == cashpilot_browser_runtime::USER;
        let (true, Some(container_id)) = (ours, container["Id"].as_str()) else {
            return Err(DockerError::Protocol(format!(
                "{name} is not a browser of this worker"
            )));
        };
        self.exec_stream(container_id, BROWSER_VIEWER_COMMAND).await
    }

    /// Start `cmd` as the browser's user with both its input and its output attached.
    pub(crate) async fn exec_stream(
        &self,
        id_or_name: &str,
        cmd: &[&str],
    ) -> Result<ExecStream, DockerError> {
        let body = serde_json::json!({
            "AttachStdin": true,
            "AttachStdout": true,
            "Tty": false,
            "User": cashpilot_browser_runtime::USER,
            "Cmd": cmd,
        })
        .to_string();
        let path = format!("/containers/{}/exec", encode_path_segment(id_or_name));
        let create = self.send_raw_once(Method::POST, &path, body.into(), Some("application/json"));
        let answer = timeout(self.timeout, create)
            .await
            .map_err(|_| DockerError::Timeout)??;
        let exec_id = Self::created_exec(answer, id_or_name)?;
        let body = serde_json::json!({"Detach": false, "Tty": false}).to_string();
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/exec/{}/start", encode_path_segment(&exec_id)))
            .header(HOST, HeaderValue::from_static("docker"))
            .header(CONTENT_TYPE, "application/json")
            .header(CONNECTION, "Upgrade")
            .header(UPGRADE, "tcp")
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| DockerError::Protocol(e.to_string()))?;
        let start = async {
            let res = self.send(req).await?;
            let status = res.status();
            if status != StatusCode::SWITCHING_PROTOCOLS {
                let body =
                    Self::read_limited_body(res.into_body(), self.max_response_bytes).await?;
                let resp = DockerResponse {
                    status: status.as_u16(),
                    body,
                };
                Self::check_status(resp, id_or_name)?;
                return Err(DockerError::Protocol(
                    "Docker did not open a two-way stream for the exec".into(),
                ));
            }
            hyper::upgrade::on(res)
                .await
                .map_err(|e| DockerError::Protocol(e.to_string()))
        };
        let stream = timeout(self.timeout, start)
            .await
            .map_err(|_| DockerError::Timeout)??;
        Ok(ExecStream::new(stream))
    }

    fn extract_error_message(resp: &DockerResponse) -> String {
        resp.json()
            .ok()
            .and_then(|v| {
                let message = v
                    .get("message")
                    .and_then(|m| m.as_str())
                    .map(ToOwned::to_owned);
                let reason = v
                    .get("reason")
                    .and_then(|r| r.as_str())
                    .map(|r| r.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|r| !r.is_empty());
                match (resp.status, message, reason) {
                    (403, Some(m), Some(r))
                        if m.contains("sockguard") || m.contains("policy denied") =>
                    {
                        Some(format!("sockguard:{r}"))
                    }
                    (_, Some(m), _) => Some(m),
                    _ => None,
                }
            })
            .unwrap_or_else(|| resp.text())
    }

    fn check_status(resp: DockerResponse, context: &str) -> Result<DockerResponse, DockerError> {
        if (200..=299).contains(&resp.status) {
            return Ok(resp);
        }
        if resp.status == 404 {
            return Err(DockerError::NotFound(context.to_owned()));
        }
        let msg = Self::extract_error_message(&resp);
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
        let query = {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            if all {
                ser.append_pair("all", "1");
            }
            if let Some(f) = filters {
                let encoded = serde_json::to_string(f)
                    .map_err(|e| DockerError::Protocol(format!("failed to encode filters: {e}")))?;
                ser.append_pair("filters", &encoded);
            }
            ser.finish()
        };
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

    /// Remove a container with its anonymous volumes (`DELETE /containers/{id}?force=1&v=1`),
    /// as docker-py's `remove(force=True, v=True)`.
    pub async fn remove_container_and_anonymous_volumes(
        &self,
        id_or_name: &str,
    ) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = format!("/containers/{seg}?force=1&v=1");
        let resp = self.request(Method::DELETE, &path, None).await?;
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    pub async fn create_container(&self, name: &str, body: &Value) -> Result<String, DockerError> {
        let path = if name.is_empty() {
            "/containers/create".to_owned()
        } else {
            let encoded: String = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("name", name)
                .finish();
            format!("/containers/create?{encoded}")
        };
        let raw_resp = self.request(Method::POST, &path, Some(body)).await?;
        Self::created(raw_resp, name)
    }

    /// Create a browser's container. The only create that may carry the browser's system call
    /// filter, so it takes the browser's description and not a body.
    pub async fn create_browser(
        &self,
        spec: &cashpilot_browser_runtime::BrowserSpec,
    ) -> Result<String, DockerError> {
        let invalid = |err: &dyn std::fmt::Display| DockerError::Protocol(err.to_string());
        let body = cashpilot_browser_runtime::create_body(spec).map_err(|err| invalid(&err))?;
        let body = serde_json::to_vec(&body).map_err(|err| invalid(&err))?;
        let name = cashpilot_browser_runtime::container_name(&spec.id);
        let path = format!("/containers/create?name={}", encode_path_segment(&name));
        let create = self.send_raw_once(Method::POST, &path, body.into(), Some("application/json"));
        let answer = timeout(self.timeout, create)
            .await
            .map_err(|_| DockerError::Timeout)??;
        Self::created(answer, &name)
    }

    fn created(raw_resp: DockerResponse, name: &str) -> Result<String, DockerError> {
        if raw_resp.status == 404 {
            // Preserve Docker/proxy error text on create 404 so callers can distinguish
            // a missing image ("No such image" / sockguard "could not resolve image") from other 404s.
            let detail = Self::extract_error_message(&raw_resp);
            let msg = if detail.trim().is_empty() {
                name.to_owned()
            } else {
                detail
            };
            return Err(DockerError::NotFound(msg));
        }
        let resp = Self::check_status(raw_resp, name)?;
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

    /// `GET /version`: full Docker Engine version JSON object (used for Podman detection).
    pub async fn version_info(&self) -> Result<Value, DockerError> {
        let resp = Self::check_status(
            self.request(Method::GET, "/version", None).await?,
            "version",
        )?;
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from /version".into(),
            ));
        }
        Ok(value)
    }

    /// Alias for `version_info`.
    pub async fn version(&self) -> Result<Value, DockerError> {
        self.version_info().await
    }

    /// `GET /version`: the daemon's `ApiVersion` (docker-py `version="auto"`).
    pub async fn api_version(&self) -> Result<String, DockerError> {
        self.version_info()
            .await?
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
        self.wait_container_with_timeout(id_or_name, WAIT_TIMEOUT)
            .await
    }

    /// `POST /containers/{id}/wait`, bounded by `req_timeout` (docker-py `wait(timeout=...)`).
    pub async fn wait_container_with_timeout(
        &self,
        id_or_name: &str,
        req_timeout: Duration,
    ) -> Result<Value, DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = format!("/containers/{seg}/wait");
        let resp = Self::check_status(
            self.request_with_timeout(Method::POST, &path, None, req_timeout)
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

    /// `GET /containers/{id}/logs?stdout=1&stderr=0`, demultiplexed (docker-py `logs(stdout=True, stderr=False)`).
    pub async fn container_logs_stdout(&self, id_or_name: &str) -> Result<String, DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = format!("/containers/{seg}/logs?stdout=1&stderr=0");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, id_or_name)?;
        Ok(demux_docker_stream(&resp.body))
    }

    /// `GET /containers/{id}/logs?stdout=0&stderr=1`, demultiplexed (docker-py `logs(stdout=False, stderr=True)`).
    pub async fn container_logs_stderr(&self, id_or_name: &str) -> Result<String, DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = format!("/containers/{seg}/logs?stdout=0&stderr=1");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, id_or_name)?;
        Ok(demux_docker_stream(&resp.body))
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

    /// Remove a volume even while a stopped container still names it
    /// (`DELETE /volumes/{name}?force=1`), as docker-py's `Volume.remove(force=True)`.
    /// Unlike [`Self::remove_volume`], a missing volume is [`DockerError::NotFound`].
    pub async fn remove_volume_forced(&self, name: &str) -> Result<(), DockerError> {
        let seg = encode_path_segment(name);
        let path = format!("/volumes/{seg}?force=1");
        let resp = self.request(Method::DELETE, &path, None).await?;
        Self::check_status(resp, name)?;
        Ok(())
    }

    /// Remove a volume, as docker-py's `Volume.remove()`: a missing volume is
    /// [`DockerError::NotFound`].
    pub async fn remove_volume_strict(&self, name: &str) -> Result<(), DockerError> {
        let seg = encode_path_segment(name);
        let path = format!("/volumes/{seg}");
        let resp = self.request(Method::DELETE, &path, None).await?;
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

    /// Fetch Docker daemon info (`GET /info`), used for available runtimes and daemon metadata.
    pub async fn info(&self) -> Result<Value, DockerError> {
        let resp = Self::check_status(self.request(Method::GET, "/info", None).await?, "info")?;
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from /info".into(),
            ));
        }
        Ok(value)
    }

    /// Restart a container (`POST /containers/{id}/restart`).
    pub async fn restart_container(
        &self,
        id_or_name: &str,
        stop_seconds: Option<u64>,
    ) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let path = match stop_seconds {
            Some(secs) => format!("/containers/{seg}/restart?t={secs}"),
            None => format!("/containers/{seg}/restart"),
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

    /// Rename a container (`POST /containers/{id}/rename?name=...`).
    pub async fn rename_container(
        &self,
        id_or_name: &str,
        new_name: &str,
    ) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("name", new_name)
            .finish();
        let path = format!("/containers/{seg}/rename?{query}");
        let resp = self.request(Method::POST, &path, None).await?;
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    /// Read container stdout+stderr logs (`GET /containers/{id}/logs`) as text, for the 8081
    /// logs routes. Demultiplexes Docker's 8-byte framed stream format when present, falling
    /// back to raw UTF-8 lossy text for TTY containers or plain mock responses. The owner
    /// migration reads logs with the strict [`Self::container_logs`] instead.
    pub async fn container_logs_text(
        &self,
        id_or_name: &str,
        tail: Option<usize>,
        since: Option<i64>,
        timestamps: bool,
    ) -> Result<String, DockerError> {
        let seg = encode_path_segment(id_or_name);
        let query = {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            ser.append_pair("stdout", "1");
            ser.append_pair("stderr", "1");
            if timestamps {
                ser.append_pair("timestamps", "1");
            }
            if let Some(n) = tail {
                ser.append_pair("tail", &n.to_string());
            }
            if let Some(ts) = since {
                ser.append_pair("since", &ts.to_string());
            }
            ser.finish()
        };
        let path = format!("/containers/{seg}/logs?{query}");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, id_or_name)?;
        Ok(demux_docker_stream(&resp.body))
    }

    /// Open a request and return its status and unread body, for answers too large to buffer.
    async fn open_stream(
        &self,
        method: Method,
        path_and_query: &str,
    ) -> Result<(u16, hyper::body::Incoming), DockerError> {
        let uri: Uri = path_and_query
            .parse()
            .map_err(|e: http::uri::InvalidUri| DockerError::Protocol(e.to_string()))?;
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(HOST, HeaderValue::from_static("docker"))
            .body(Full::new(Bytes::new()))
            .map_err(|e| DockerError::Protocol(e.to_string()))?;
        let res = self.send(req).await?;
        Ok((res.status().as_u16(), res.into_body()))
    }

    /// Read a container's log window as a stream and hand each line to `on_line`, as 3.x
    /// `orchestrator.grep_container_logs` reads it (`logs(stream=True, follow=False, since=...)`):
    /// lines split on `\n` only, a record with no newline kept to its last
    /// [`MAX_PENDING_LOG_BYTES`], so the window never sits in memory at once. Each read waits
    /// at most the client's timeout, as docker-py's socket timeout does.
    pub async fn container_log_lines<F>(
        &self,
        id_or_name: &str,
        since: Option<i64>,
        timestamps: bool,
        mut on_line: F,
    ) -> Result<(), DockerError>
    where
        F: FnMut(&str),
    {
        let seg = encode_path_segment(id_or_name);
        let query = {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            ser.append_pair("stdout", "1");
            ser.append_pair("stderr", "1");
            if timestamps {
                ser.append_pair("timestamps", "1");
            }
            if let Some(ts) = since {
                ser.append_pair("since", &ts.to_string());
            }
            ser.finish()
        };
        let path = format!("/containers/{seg}/logs?{query}");
        let (status, mut body) = timeout(self.timeout, self.open_stream(Method::GET, &path))
            .await
            .map_err(|_| DockerError::Timeout)??;
        if !(200..=299).contains(&status) {
            let bytes = timeout(
                self.timeout,
                Self::read_limited_body(body, self.max_response_bytes),
            )
            .await
            .map_err(|_| DockerError::Timeout)??;
            Self::check_status(
                DockerResponse {
                    status,
                    body: bytes,
                },
                id_or_name,
            )?;
            return Ok(());
        }
        let mut demux = StreamDemux::default();
        let mut pending: Vec<u8> = Vec::new();
        let mut payload: Vec<u8> = Vec::new();
        loop {
            let frame = timeout(self.timeout, body.frame())
                .await
                .map_err(|_| DockerError::Timeout)?;
            let Some(frame) = frame else {
                break;
            };
            let frame = frame.map_err(|e| DockerError::Protocol(e.to_string()))?;
            if let Ok(data) = frame.into_data() {
                demux.push(&data, &mut payload);
                drain_log_lines(&mut pending, &mut payload, &mut on_line);
            }
        }
        demux.finish(&mut payload);
        drain_log_lines(&mut pending, &mut payload, &mut on_line);
        if !pending.is_empty() {
            on_line(&String::from_utf8_lossy(&pending));
        }
        Ok(())
    }

    /// Inspect an image by ref or ID (`GET /images/{ref}/json`).
    pub async fn inspect_image(&self, image_ref: &str) -> Result<Value, DockerError> {
        let seg = encode_path_segment(image_ref);
        let path = format!("/images/{seg}/json");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, image_ref)?;
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from image inspect".into(),
            ));
        }
        Ok(value)
    }

    /// Default 3.x deadline for `orchestrator.check_image` pulls (900 seconds).
    pub const IMAGE_CHECK_PULL_TIMEOUT: Duration = Duration::from_secs(900);

    /// Pull an image (`POST /images/create?fromImage=...&tag=...`) with a per-read idle timeout
    /// (`self.timeout`) instead of a total transfer deadline, matching 3.x's docker-py read timeout.
    pub async fn pull_image(&self, image_ref: &str) -> Result<(), DockerError> {
        self.pull_image_stream_inner(image_ref, Some(self.timeout))
            .await
    }

    /// Pull an image (`POST /images/create?fromImage=...&tag=...`), streaming newline-delimited
    /// JSON progress lines without buffering the whole response, with no internal deadline
    /// (callers bound their own wait or share the pull across checks).
    pub async fn pull_image_stream(&self, image_ref: &str) -> Result<(), DockerError> {
        self.pull_image_stream_inner(image_ref, None).await
    }

    async fn pull_image_stream_inner(
        &self,
        image_ref: &str,
        per_read_timeout: Option<Duration>,
    ) -> Result<(), DockerError> {
        const MAX_PULL_LINE_BYTES: usize = 1024 * 1024;
        let query = {
            let (from_image, tag) = split_image_ref(image_ref);
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            ser.append_pair("fromImage", from_image);
            // docker-py and 3.x pull `tag or "latest"`: Docker reads an empty tag as every tag
            // of the repository. A digest reference already names one image.
            match tag {
                Some(t) => {
                    ser.append_pair("tag", t);
                }
                None if !image_ref.contains('@') => {
                    ser.append_pair("tag", "latest");
                }
                None => {}
            }
            ser.finish()
        };
        let path = format!("/images/create?{query}");
        let (status, mut body) = match per_read_timeout {
            Some(limit) => timeout(limit, self.open_stream(Method::POST, &path))
                .await
                .map_err(|_| DockerError::Timeout)??,
            None => self.open_stream(Method::POST, &path).await?,
        };
        if !(200..=299).contains(&status) {
            let bytes = match per_read_timeout {
                Some(limit) => timeout(
                    limit,
                    Self::read_limited_body(body, self.max_response_bytes),
                )
                .await
                .map_err(|_| DockerError::Timeout)??,
                None => Self::read_limited_body(body, self.max_response_bytes).await?,
            };
            let resp = DockerResponse {
                status,
                body: bytes,
            };
            let msg = Self::extract_error_message(&resp);
            return Err(DockerError::Api {
                status,
                message: msg,
            });
        }
        let check_line = |raw: &[u8]| -> Result<(), DockerError> {
            let trimmed = raw.trim_ascii();
            if trimmed.is_empty() {
                return Ok(());
            }
            let obj = serde_json::from_slice::<Value>(trimmed).map_err(|_| {
                DockerError::Protocol("a line of the image pull stream is not JSON".into())
            })?;
            if let Some(err_val) = obj.as_object().and_then(|m| m.get("error")) {
                let msg = match err_val {
                    Value::Null | Value::Bool(false) => None,
                    Value::String(s) if s.is_empty() => None,
                    Value::String(s) => Some(s.clone()),
                    other => Some(other.to_string()),
                };
                if let Some(message) = msg {
                    return Err(DockerError::Api {
                        status: 500,
                        message,
                    });
                }
            }
            Ok(())
        };
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let next_frame = match per_read_timeout {
                Some(limit) => tokio::time::timeout(limit, body.frame())
                    .await
                    .map_err(|_| DockerError::Timeout)?,
                None => body.frame().await,
            };
            let Some(frame) = next_frame else {
                break;
            };
            let frame = frame.map_err(|e| DockerError::Protocol(e.to_string()))?;
            let Some(chunk) = frame.data_ref() else {
                continue;
            };
            for &b in chunk.iter() {
                if b == b'\n' {
                    check_line(&pending)?;
                    pending.clear();
                } else {
                    if pending.len() >= MAX_PULL_LINE_BYTES {
                        return Err(DockerError::Protocol(
                            "a line of the image pull stream exceeded the size limit".into(),
                        ));
                    }
                    pending.push(b);
                }
            }
        }
        if !pending.is_empty() {
            check_line(&pending)?;
        }
        Ok(())
    }

    /// Pull an image (`POST /images/create?fromImage=...&tag=...`), streaming newline-delimited
    /// JSON progress lines without buffering the whole response, under an overall `deadline`.
    pub async fn pull_image_with_deadline(
        &self,
        image_ref: &str,
        deadline: Duration,
    ) -> Result<(), DockerError> {
        tokio::time::timeout(deadline, self.pull_image_stream(image_ref))
            .await
            .unwrap_or(Err(DockerError::Timeout))
    }

    /// Create an exec instance inside a running container (`POST /containers/{id}/exec`).
    pub async fn exec_create(
        &self,
        id_or_name: &str,
        cmd: &[String],
    ) -> Result<String, DockerError> {
        let body = serde_json::json!({
            "AttachStdout": true,
            "AttachStderr": true,
            "Cmd": cmd,
        });
        let path = format!("/containers/{}/exec", encode_path_segment(id_or_name));
        let answer = self.request(Method::POST, &path, Some(&body)).await?;
        Self::created_exec(answer, id_or_name)
    }

    fn created_exec(answer: DockerResponse, id_or_name: &str) -> Result<String, DockerError> {
        let value = Self::check_status(answer, id_or_name)?.json()?;
        let id = value
            .get("Id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| DockerError::Protocol("missing or empty Id in /exec response".into()))?;
        Ok(id.to_owned())
    }

    /// Start an exec instance and return its demultiplexed output (`POST /exec/{id}/start`).
    pub async fn exec_start(&self, exec_id: &str) -> Result<String, DockerError> {
        let seg = encode_path_segment(exec_id);
        let path = format!("/exec/{seg}/start");
        let body = serde_json::json!({
            "Detach": false,
            "Tty": false,
        });
        let resp = Self::check_status(
            self.request(Method::POST, &path, Some(&body)).await?,
            exec_id,
        )?;
        Ok(demux_docker_stream(&resp.body))
    }

    /// Run a command inside a container and return `(exit_code, output)`, as docker-py's
    /// `container.exec_run(cmd)` does: stdout and stderr demultiplexed into one text, and the
    /// exit code read back from the exec's inspect (`None` when Docker reports none).
    pub async fn exec_run(
        &self,
        id_or_name: &str,
        cmd: &[String],
    ) -> Result<(Option<i64>, String), DockerError> {
        let exec_id = self.exec_create(id_or_name, cmd).await?;
        let output = self.exec_start(&exec_id).await?;
        let inspect = self.exec_inspect(&exec_id).await?;
        Ok((inspect.get("ExitCode").and_then(Value::as_i64), output))
    }

    /// Read a container path as Docker's tar archive (`GET /containers/{id}/archive?path=`),
    /// refusing an archive larger than `max_bytes` with [`DockerError::ResponseTooLarge`].
    pub async fn get_archive(
        &self,
        id_or_name: &str,
        path: &str,
        max_bytes: usize,
    ) -> Result<Bytes, DockerError> {
        let seg = encode_path_segment(id_or_name);
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("path", path)
            .finish();
        let req_path = format!("/containers/{seg}/archive?{query}");
        let (status, mut body) = timeout(self.timeout, self.open_stream(Method::GET, &req_path))
            .await
            .map_err(|_| DockerError::Timeout)??;
        let limit = if (200..=299).contains(&status) {
            max_bytes
        } else {
            self.max_response_bytes
        };
        let mut out = Vec::new();
        loop {
            let frame = timeout(self.timeout, body.frame())
                .await
                .map_err(|_| DockerError::Timeout)?;
            let Some(frame) = frame else {
                break;
            };
            let frame = frame.map_err(|e| DockerError::Protocol(e.to_string()))?;
            let Some(chunk) = frame.data_ref() else {
                continue;
            };
            if out.len().saturating_add(chunk.len()) > limit {
                return Err(DockerError::ResponseTooLarge { limit });
            }
            out.extend_from_slice(chunk);
        }
        let resp = Self::check_status(
            DockerResponse {
                status,
                body: Bytes::from(out),
            },
            id_or_name,
        )?;
        Ok(resp.body)
    }

    /// Write a tar archive into a container directory (`PUT /containers/{id}/archive?path=`),
    /// matching docker-py's `container.put_archive(path, data)`.
    pub async fn put_archive(
        &self,
        id_or_name: &str,
        path: &str,
        tar_bytes: Bytes,
    ) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("path", path)
            .finish();
        let req_path = format!("/containers/{seg}/archive?{query}");
        let resp = timeout(
            self.timeout,
            self.send_raw_once(Method::PUT, &req_path, tar_bytes, Some("application/x-tar")),
        )
        .await
        .map_err(|_| DockerError::Timeout)??;
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    /// Delete an image by ID or ref (`DELETE /images/{id}`), never forced.
    pub async fn remove_image(&self, image_id: &str) -> Result<(), DockerError> {
        let seg = encode_path_segment(image_id);
        let path = format!("/images/{seg}");
        let resp = self.request(Method::DELETE, &path, None).await?;
        Self::check_status(resp, image_id)?;
        Ok(())
    }

    /// Pause a running container (`POST /containers/{id}/pause`).
    pub async fn pause_container(&self, id_or_name: &str) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let resp = self
            .request(Method::POST, &format!("/containers/{seg}/pause"), None)
            .await?;
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    /// Unpause a paused container (`POST /containers/{id}/unpause`).
    pub async fn unpause_container(&self, id_or_name: &str) -> Result<(), DockerError> {
        let seg = encode_path_segment(id_or_name);
        let resp = self
            .request(Method::POST, &format!("/containers/{seg}/unpause"), None)
            .await?;
        Self::check_status(resp, id_or_name)?;
        Ok(())
    }

    /// Inspect an exec instance (`GET /exec/{id}/json`).
    pub async fn exec_inspect(&self, exec_id: &str) -> Result<Value, DockerError> {
        let seg = encode_path_segment(exec_id);
        let path = format!("/exec/{seg}/json");
        let resp = Self::check_status(self.request(Method::GET, &path, None).await?, exec_id)?;
        let value = resp.json()?;
        if !value.is_object() {
            return Err(DockerError::Protocol(
                "expected JSON object from exec inspect".into(),
            ));
        }
        Ok(value)
    }
}

/// Split an image reference into `(fromImage, optional tag)` for `/images/create`.
/// Preserves `@sha256:...` digests in `fromImage` and avoids splitting a registry port `:5000`.
fn split_image_ref(image_ref: &str) -> (&str, Option<&str>) {
    if image_ref.contains('@') {
        return (image_ref, None);
    }
    let after_slash = image_ref.rfind('/').map_or(0, |i| i + 1);
    if let Some(colon) = image_ref[after_slash..].rfind(':') {
        let idx = after_slash + colon;
        (&image_ref[..idx], Some(&image_ref[idx + 1..]))
    } else {
        (image_ref, None)
    }
}

/// Move `payload` onto `pending` and hand every complete `\n`-ended line to `on_line`; keep
/// the unterminated rest to its last [`MAX_PENDING_LOG_BYTES`].
fn drain_log_lines<F: FnMut(&str)>(pending: &mut Vec<u8>, payload: &mut Vec<u8>, on_line: &mut F) {
    pending.append(payload);
    let mut start = 0;
    while let Some(nl) = pending[start..].iter().position(|b| *b == b'\n') {
        on_line(&String::from_utf8_lossy(&pending[start..start + nl]));
        start += nl + 1;
    }
    pending.drain(..start);
    if pending.len() > MAX_PENDING_LOG_BYTES {
        pending.drain(..pending.len() - MAX_PENDING_LOG_BYTES);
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

/// `orchestrator._MAX_PENDING_LOG_BYTES`: the most of one unterminated log record kept.
pub const MAX_PENDING_LOG_BYTES: usize = 1 << 20;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum DemuxMode {
    #[default]
    Unknown,
    Framed,
    Raw,
}

/// Incremental demultiplexer for Docker's attach stream (8-byte header per frame:
/// `[stream_type, 0, 0, 0, be_u32_len]`), as docker-py reads it frame by frame. A stream whose
/// first eight bytes are no frame header is a TTY's raw stream and passes through as it is.
/// A last frame cut short yields the bytes it has, as docker-py's read does.
#[derive(Default)]
pub struct StreamDemux {
    mode: DemuxMode,
    header: Vec<u8>,
    remaining: usize,
}

fn is_frame_header(h: &[u8]) -> bool {
    h.len() >= 8 && matches!(h[0], 0..=2) && h[1..4] == [0, 0, 0]
}

impl StreamDemux {
    /// Feed `chunk`; the payload bytes it completes are appended to `out`.
    pub fn push(&mut self, mut chunk: &[u8], out: &mut Vec<u8>) {
        while !chunk.is_empty() {
            match self.mode {
                DemuxMode::Raw => {
                    out.extend_from_slice(chunk);
                    return;
                }
                DemuxMode::Framed if self.remaining > 0 => {
                    let take = self.remaining.min(chunk.len());
                    out.extend_from_slice(&chunk[..take]);
                    self.remaining -= take;
                    chunk = &chunk[take..];
                }
                DemuxMode::Unknown | DemuxMode::Framed => {
                    let need = 8 - self.header.len();
                    let take = need.min(chunk.len());
                    self.header.extend_from_slice(&chunk[..take]);
                    chunk = &chunk[take..];
                    if self.header.len() < 8 {
                        return;
                    }
                    if !is_frame_header(&self.header) {
                        // Not a frame: a TTY stream from the start, or the rest of one that
                        // stopped being framed. Either way the bytes are the log.
                        self.mode = DemuxMode::Raw;
                        out.append(&mut self.header);
                        continue;
                    }
                    self.mode = DemuxMode::Framed;
                    self.remaining = u32::from_be_bytes([
                        self.header[4],
                        self.header[5],
                        self.header[6],
                        self.header[7],
                    ]) as usize;
                    self.header.clear();
                }
            }
        }
    }

    /// End of stream: a header that never completed is raw text if nothing was framed.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if self.mode == DemuxMode::Unknown {
            out.append(&mut self.header);
        }
        self.header.clear();
    }
}

/// Demultiplex a whole buffered attach stream (see [`StreamDemux`]).
pub fn demux_docker_stream(raw: &[u8]) -> String {
    let mut demux = StreamDemux::default();
    let mut out = Vec::with_capacity(raw.len());
    demux.push(raw, &mut out);
    demux.finish(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod archive_timeout_tests {
    use super::*;
    use std::io::{Read, Write};

    #[tokio::test]
    async fn get_archive_uses_per_read_timeout_not_total_timeout() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/x-tar\r\nTransfer-Encoding: chunked\r\n\r\n",
            );
            let _ = sock.flush();
            // 6 chunks 500 ms apart = 3 s in total, over the client's 2 s timeout. Each read has
            // 1.5 s to spare, so a busy machine does not fail it.
            for _ in 0..6 {
                std::thread::sleep(Duration::from_millis(500));
                let _ = sock.write_all(b"4\r\nabcd\r\n");
                let _ = sock.flush();
            }
            let _ = sock.write_all(b"0\r\n\r\n");
            let _ = sock.flush();
        });
        let client = DockerClient::from_host(&format!("tcp://{addr}"))
            .unwrap()
            .with_timeout(Duration::from_secs(2));
        let bytes = tokio::time::timeout(
            Duration::from_secs(30),
            client.get_archive("cid-slow", "/data", 1024 * 1024),
        )
        .await
        .expect("archive test timed out")
        .expect("per-read timeout must allow slow stream whose total duration exceeds timeout");
        assert_eq!(bytes.as_ref(), b"abcdabcdabcdabcdabcdabcd");
    }

    #[tokio::test]
    async fn pull_image_stream_has_no_per_read_timeout() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
            );
            let _ = sock.flush();
            // Far longer than the 25 ms request timeout, so a slow test client cannot hide one.
            std::thread::sleep(Duration::from_secs(1));
            let line = b"{\"status\":\"Pull complete\"}\n";
            let chunk = format!("{:x}\r\n", line.len());
            let _ = sock.write_all(chunk.as_bytes());
            let _ = sock.write_all(line);
            let _ = sock.write_all(b"\r\n0\r\n\r\n");
            let _ = sock.flush();
        });
        let client = DockerClient::from_host(&format!("tcp://{addr}"))
            .unwrap()
            .with_timeout(Duration::from_millis(25));
        tokio::time::timeout(
            Duration::from_secs(10),
            client.pull_image_stream("example/slow-pull:latest"),
        )
        .await
        .expect("pull_image_stream outer test timeout")
        .expect("pull_image_stream must not apply self.timeout as a per-read limit");
        let _ = server.join();
    }
}
