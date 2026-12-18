//! Minimal async Docker Engine HTTP/1.1 client supporting Unix domain sockets
//! (`unix:///var/run/docker.sock`) and TCP (`http://` / `tcp://`) endpoints.

use std::fmt;
#[cfg(unix)]
use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONTENT_TYPE, HOST};
use http::{HeaderValue, Method, Request, Uri};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerEndpoint {
    #[cfg(unix)]
    Unix(PathBuf),
    Tcp {
        host: String,
        port: u16,
    },
}

impl DockerEndpoint {
    pub fn parse(raw: &str) -> Result<Self, DockerError> {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("unix://") {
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
        let normalized = if let Some(rest) = trimmed.strip_prefix("tcp://") {
            format!("http://{rest}")
        } else {
            trimmed.to_owned()
        };
        let url = Url::parse(&normalized)
            .map_err(|_| DockerError::InvalidEndpoint("invalid Docker host URL".into()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(DockerError::InvalidEndpoint(
                "unsupported Docker scheme".into(),
            ));
        }
        let host = url
            .host_str()
            .ok_or_else(|| DockerError::InvalidEndpoint("missing Docker host".into()))?
            .to_owned();
        let port = url.port_or_known_default().unwrap_or(2375);
        Ok(Self::Tcp { host, port })
    }
}

#[derive(Debug)]
pub enum DockerError {
    InvalidEndpoint(String),
    Connect(String),
    Protocol(String),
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
}

impl DockerClient {
    pub fn new(endpoint: DockerEndpoint) -> Self {
        Self {
            endpoint,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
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
        timeout(
            self.timeout,
            self.send_once(method, path_and_query, json_body),
        )
        .await
        .map_err(|_| DockerError::Timeout)?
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
                let bytes = res
                    .into_body()
                    .collect()
                    .await
                    .map_err(|e| DockerError::Protocol(e.to_string()))?
                    .to_bytes();
                (status, bytes)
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
                let bytes = res
                    .into_body()
                    .collect()
                    .await
                    .map_err(|e| DockerError::Protocol(e.to_string()))?
                    .to_bytes();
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

    pub async fn stop_container(&self, id_or_name: &str) -> Result<(), DockerError> {
        let path = format!("/containers/{id_or_name}/stop");
        let resp = self.request(Method::POST, &path, None).await?;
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
