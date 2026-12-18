//! Minimal async HTTP/1.1 + HTTPS transport built on `hyper` + `tokio-rustls`
//! (zero new external dependencies), with cookie jar, redirects, timeouts, and
//! per-provider base URL overrides for local mock-server parity tests.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::header::{COOKIE, HOST, LOCATION, SET_COOKIE, USER_AGENT};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Uri};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use url::Url;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) CashPilot/4.0";

/// Optional base URL overrides keyed by provider slug (or secondary key like `"repocket_firebase"`).
#[derive(Debug, Default, Clone)]
pub struct EndpointOverrides {
    bases: BTreeMap<String, String>,
}

impl EndpointOverrides {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_base(mut self, key: impl Into<String>, base_url: impl Into<String>) -> Self {
        self.bases
            .insert(key.into(), base_url.into().trim_end_matches('/').to_owned());
        self
    }

    pub fn resolve<'a>(&'a self, key: &str, default_base: &'a str) -> &'a str {
        self.bases
            .get(key)
            .map(String::as_str)
            .unwrap_or_else(|| default_base.trim_end_matches('/'))
    }
}

#[derive(Debug)]
pub enum HttpError {
    InvalidUrl(String),
    Connect(String),
    Tls(String),
    Protocol(String),
    Timeout,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(e) => write!(f, "invalid URL: {e}"),
            Self::Connect(e) => write!(f, "connection failed: {e}"),
            Self::Tls(e) => write!(f, "TLS error: {e}"),
            Self::Protocol(e) => write!(f, "HTTP error: {e}"),
            Self::Timeout => write!(f, "request timed out"),
        }
    }
}

impl std::error::Error for HttpError {}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub method: String,
    pub path_suffix: String,
    pub status: u16,
    pub headers: BTreeMap<String, Vec<String>>,
    pub body: Bytes,
    pub final_path: String,
}

impl HttpResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .get(&lower)
            .and_then(|vals| vals.first())
            .map(String::as_str)
    }

    /// Convert into a `cashpilot_collectors::Response` ready for `cashpilot_collectors::parse`.
    pub fn into_collector_response(self) -> cashpilot_collectors::Response {
        let text = self.text();
        let json = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
        cashpilot_collectors::Response {
            method: self.method,
            path_suffix: self.path_suffix,
            status: self.status,
            json,
            text: Some(text),
            final_path: Some(self.final_path),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct CookieJar {
    cookies: Arc<Mutex<BTreeMap<String, String>>>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, name: impl Into<String>, value: impl Into<String>) {
        if let Ok(mut guard) = self.cookies.lock() {
            guard.insert(name.into(), value.into());
        }
    }

    pub fn get(&self, name: &str) -> Option<String> {
        self.cookies.lock().ok()?.get(name).cloned()
    }

    pub fn absorb_set_cookie(&self, header_val: &str) {
        let first = header_val.split(';').next().unwrap_or("").trim();
        if let Some((name, value)) = first.split_once('=') {
            let name = name.trim();
            if !name.is_empty() {
                self.set(name, value.trim());
            }
        }
    }

    pub fn header_value(&self) -> Option<String> {
        let guard = self.cookies.lock().ok()?;
        if guard.is_empty() {
            return None;
        }
        let pairs: Vec<String> = guard.iter().map(|(k, v)| format!("{k}={v}")).collect();
        Some(pairs.join("; "))
    }
}

fn load_system_roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    let mut candidates = Vec::new();
    if let Ok(file) = std::env::var("SSL_CERT_FILE")
        && !file.trim().is_empty()
    {
        candidates.push(file);
    }
    for path in [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
        "/etc/ssl/ca-bundle.pem",
    ] {
        candidates.push(path.to_owned());
    }
    for path in candidates {
        if Path::new(&path).is_file()
            && let Ok(certs) = CertificateDer::pem_file_iter(&path)
        {
            for cert in certs.flatten() {
                let _ = roots.add(cert);
            }
            if !roots.is_empty() {
                break;
            }
        }
    }
    roots
}

#[derive(Clone)]
pub struct HttpClient {
    timeout: Duration,
    tls: Arc<ClientConfig>,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new(DEFAULT_TIMEOUT)
    }
}

impl HttpClient {
    #[allow(deprecated)]
    pub fn new(req_timeout: Duration) -> Self {
        let roots = load_system_roots();
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
        Self {
            timeout: req_timeout,
            tls: Arc::new(config),
        }
    }

    pub async fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        cookies: Option<&CookieJar>,
        follow_redirects: bool,
    ) -> Result<HttpResponse, HttpError> {
        self.send(Method::GET, url, headers, None, cookies, follow_redirects)
            .await
    }

    pub async fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
        cookies: Option<&CookieJar>,
    ) -> Result<HttpResponse, HttpError> {
        let mut all_headers: Vec<(&str, &str)> = headers.to_vec();
        if !all_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            all_headers.push(("Content-Type", "application/json"));
        }
        let payload = serde_json::to_vec(body).unwrap_or_default();
        self.send(
            Method::POST,
            url,
            &all_headers,
            Some(Bytes::from(payload)),
            cookies,
            false,
        )
        .await
    }

    pub async fn post_form(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        fields: &[(&str, &str)],
        cookies: Option<&CookieJar>,
    ) -> Result<HttpResponse, HttpError> {
        let mut all_headers: Vec<(&str, &str)> = headers.to_vec();
        all_headers.push(("Content-Type", "application/x-www-form-urlencoded"));
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields.iter().copied())
            .finish();
        self.send(
            Method::POST,
            url,
            &all_headers,
            Some(Bytes::from(encoded)),
            cookies,
            false,
        )
        .await
    }

    pub async fn send(
        &self,
        method: Method,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<Bytes>,
        cookies: Option<&CookieJar>,
        follow_redirects: bool,
    ) -> Result<HttpResponse, HttpError> {
        let mut current_url = Url::parse(url).map_err(|e| HttpError::InvalidUrl(e.to_string()))?;
        let mut current_method = method.clone();
        let mut current_body = body;
        let orig_path = current_url.path().to_owned();

        for _ in 0..6 {
            let resp = timeout(
                self.timeout,
                self.send_once(
                    current_method.clone(),
                    &current_url,
                    headers,
                    current_body.clone(),
                    cookies,
                ),
            )
            .await
            .map_err(|_| HttpError::Timeout)??;

            if follow_redirects
                && matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = resp.header("location")
                && let Ok(next) = current_url.join(loc)
            {
                if matches!(resp.status, 301..=303) {
                    current_method = Method::GET;
                    current_body = None;
                }
                current_url = next;
                continue;
            }
            return Ok(HttpResponse {
                method: method.as_str().to_owned(),
                path_suffix: orig_path,
                final_path: current_url.path().to_owned(),
                ..resp
            });
        }
        Err(HttpError::Protocol("too many redirects".into()))
    }

    async fn send_once(
        &self,
        method: Method,
        url: &Url,
        headers: &[(&str, &str)],
        body: Option<Bytes>,
        cookies: Option<&CookieJar>,
    ) -> Result<HttpResponse, HttpError> {
        let scheme = url.scheme();
        let host = url
            .host_str()
            .ok_or_else(|| HttpError::InvalidUrl("missing host".into()))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| HttpError::InvalidUrl("unsupported scheme".into()))?;
        let addr = format!("{host}:{port}");
        let stream = TcpStream::connect(&addr)
            .await
            .map_err(|e| HttpError::Connect(e.to_string()))?;

        let path_and_query = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_owned(),
        };
        let uri: Uri = path_and_query
            .parse()
            .map_err(|e: http::uri::InvalidUri| HttpError::InvalidUrl(e.to_string()))?;

        let mut req_headers = HeaderMap::new();
        let host_header = match url.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_owned(),
        };
        req_headers.insert(
            HOST,
            HeaderValue::from_str(&host_header)
                .map_err(|e| HttpError::InvalidUrl(e.to_string()))?,
        );
        req_headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
        for &(k, v) in headers {
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                req_headers.insert(name, val);
            }
        }
        if let Some(jar) = cookies
            && let Some(cookie_str) = jar.header_value()
            && !req_headers.contains_key(COOKIE)
            && let Ok(val) = HeaderValue::from_str(&cookie_str)
        {
            req_headers.insert(COOKIE, val);
        }

        let mut builder = Request::builder().method(method.clone()).uri(uri);
        for (k, v) in &req_headers {
            builder = builder.header(k, v);
        }
        let req = builder
            .body(Full::new(body.unwrap_or_default()))
            .map_err(|e| HttpError::Protocol(e.to_string()))?;

        let (status, resp_headers, resp_body) = if scheme == "https" {
            let server_name =
                ServerName::try_from(host.to_owned()).map_err(|e| HttpError::Tls(e.to_string()))?;
            let connector = TlsConnector::from(Arc::clone(&self.tls));
            let tls_stream = connector
                .connect(server_name, stream)
                .await
                .map_err(|e| HttpError::Tls(e.to_string()))?;
            let io = TokioIo::new(tls_stream);
            let (mut sender, conn) = http1::handshake(io)
                .await
                .map_err(|e| HttpError::Protocol(e.to_string()))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let res = sender
                .send_request(req)
                .await
                .map_err(|e| HttpError::Protocol(e.to_string()))?;
            let status = res.status().as_u16();
            let hdrs = res.headers().clone();
            let bytes = res
                .into_body()
                .collect()
                .await
                .map_err(|e| HttpError::Protocol(e.to_string()))?
                .to_bytes();
            (status, hdrs, bytes)
        } else {
            let io = TokioIo::new(stream);
            let (mut sender, conn) = http1::handshake(io)
                .await
                .map_err(|e| HttpError::Protocol(e.to_string()))?;
            tokio::spawn(async move {
                let _ = conn.await;
            });
            let res = sender
                .send_request(req)
                .await
                .map_err(|e| HttpError::Protocol(e.to_string()))?;
            let status = res.status().as_u16();
            let hdrs = res.headers().clone();
            let bytes = res
                .into_body()
                .collect()
                .await
                .map_err(|e| HttpError::Protocol(e.to_string()))?
                .to_bytes();
            (status, hdrs, bytes)
        };

        let mut header_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, value) in &resp_headers {
            if let Ok(text) = value.to_str() {
                if name == SET_COOKIE
                    && let Some(jar) = cookies
                {
                    jar.absorb_set_cookie(text);
                }
                header_map
                    .entry(name.as_str().to_ascii_lowercase())
                    .or_default()
                    .push(text.to_owned());
            }
        }
        // Keep location header accessible even if mixed case.
        if let Some(loc) = resp_headers.get(LOCATION).and_then(|v| v.to_str().ok()) {
            header_map
                .entry("location".to_owned())
                .or_insert_with(|| vec![loc.to_owned()]);
        }

        Ok(HttpResponse {
            method: method.as_str().to_owned(),
            path_suffix: url.path().to_owned(),
            status,
            headers: header_map,
            body: resp_body,
            final_path: url.path().to_owned(),
        })
    }
}
