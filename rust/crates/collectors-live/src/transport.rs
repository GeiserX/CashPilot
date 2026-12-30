//! Minimal async HTTP/1.1 + HTTPS transport built on `hyper` + `tokio-rustls`
//! with embedded `webpki-roots`, host-scoped cookie jar, cross-origin redirect
//! header stripping, transient error classification, retries, timeouts, and
//! per-provider base URL overrides for local mock-server parity tests.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use cashpilot_collectors::{ErrorKind, Output};
use http::header::{ACCEPT, COOKIE, HOST, LOCATION, SET_COOKIE, USER_AGENT};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Request, Uri};
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsConnector;
use url::Url;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) CashPilot/4.0";
pub const DEFAULT_RETRY_COUNT: usize = 2;
pub const DEFAULT_RETRY_BACKOFF: Duration = Duration::from_secs(1);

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

    pub fn get(&self, key: &str) -> Option<&str> {
        self.bases.get(key).map(String::as_str)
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

impl HttpError {
    /// Port of `app/collectors/base.py:classify_exception` for transport errors.
    /// Network, TLS, protocol, and timeout failures are `Transient`; invalid URLs
    /// remain unclassified (`None`).
    pub fn error_kind(&self) -> Option<ErrorKind> {
        classify_http_error(self)
    }

    pub fn is_transient(&self) -> bool {
        self.error_kind() == Some(ErrorKind::Transient)
    }

    /// Build a collector `Output` preserving `ErrorKind::Transient` for network errors.
    pub fn into_output(self, context: &str) -> Output {
        let mut out = Output::unclassified(format!("{context}: {self}"));
        out.error_kind = self.error_kind();
        out
    }
}

/// Port of `app/collectors/base.py:classify_exception` for HTTP transport errors.
pub fn classify_http_error(err: &HttpError) -> Option<ErrorKind> {
    match err {
        HttpError::Timeout | HttpError::Connect(_) | HttpError::Tls(_) | HttpError::Protocol(_) => {
            Some(ErrorKind::Transient)
        }
        HttpError::InvalidUrl(_) => None,
    }
}

/// Port of `app/collectors/base.py:BaseCollector._retry`:
/// retries up to `max_retries` (default 2) on transient network/timeout errors
/// with exponential backoff `base_backoff * 2^attempt`.
pub async fn retry_transient<F, Fut, T>(
    max_retries: usize,
    base_backoff: Duration,
    mut op: F,
) -> Result<T, HttpError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, HttpError>>,
{
    let mut attempt = 0usize;
    loop {
        match op().await {
            Ok(val) => return Ok(val),
            Err(err) if err.is_transient() && attempt < max_retries => {
                let factor = 1u32.checked_shl(attempt as u32).unwrap_or(u32::MAX);
                let wait = base_backoff.saturating_mul(factor);
                if !wait.is_zero() {
                    sleep(wait).await;
                }
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct CookieEntry {
    value: String,
    /// True when the cookie was set with an explicit `Domain=` attribute (matches subdomains).
    domain_wide: bool,
}

/// Host-scoped cookie jar: cookies are bound to the host (or explicit `Domain=` suffix)
/// that set them so redirecting to another host never leaks session cookies.
#[derive(Debug, Default, Clone)]
pub struct CookieJar {
    /// Keyed by `(host_lowercase, cookie_name)`.
    cookies: Arc<Mutex<BTreeMap<(String, String), CookieEntry>>>,
}

fn normalize_host(host: &str) -> String {
    host.trim().trim_start_matches('.').to_ascii_lowercase()
}

fn host_matches(req_host: &str, cookie_host: &str, domain_wide: bool) -> bool {
    if req_host == cookie_host {
        return true;
    }
    if domain_wide && req_host.len() > cookie_host.len() && req_host.ends_with(cookie_host) {
        let boundary = req_host.len() - cookie_host.len() - 1;
        return req_host.as_bytes()[boundary] == b'.';
    }
    false
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set a cookie strictly scoped to `host` (host-only, no subdomain sharing).
    pub fn set_for_host(&self, host: &str, name: impl Into<String>, value: impl Into<String>) {
        let host_norm = normalize_host(host);
        if host_norm.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.cookies.lock() {
            guard.insert(
                (host_norm, name.into()),
                CookieEntry {
                    value: value.into(),
                    domain_wide: false,
                },
            );
        }
    }

    /// Set a cookie strictly scoped to the host of `url`.
    pub fn set_for_url(&self, url: &str, name: impl Into<String>, value: impl Into<String>) {
        if let Ok(parsed) = Url::parse(url)
            && let Some(host) = parsed.host_str()
        {
            self.set_for_host(host, name, value);
        }
    }

    /// Read a cookie value for `host` (matching exact host or explicit `Domain=` parent).
    pub fn get_for_host(&self, host: &str, name: &str) -> Option<String> {
        let req_host = normalize_host(host);
        let guard = self.cookies.lock().ok()?;
        if let Some(entry) = guard.get(&(req_host.clone(), name.to_owned())) {
            return Some(entry.value.clone());
        }
        guard
            .iter()
            .find(|((c_host, c_name), entry)| {
                c_name == name && host_matches(&req_host, c_host, entry.domain_wide)
            })
            .map(|(_, entry)| entry.value.clone())
    }

    /// Read a cookie value for the host of `url`.
    pub fn get_for_url(&self, url: &str, name: &str) -> Option<String> {
        let parsed = Url::parse(url).ok()?;
        let host = parsed.host_str()?;
        self.get_for_host(host, name)
    }

    /// Parse a `Set-Cookie` header received from `request_host` and store it scoped to its host
    /// (or explicit `Domain=` if it domain-matches `request_host`).
    pub fn absorb_set_cookie_for_host(&self, request_host: &str, header_val: &str) {
        let mut parts = header_val.split(';');
        let first = parts.next().unwrap_or("").trim();
        let Some((name, value)) = first.split_once('=') else {
            return;
        };
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let req_host = normalize_host(request_host);
        if req_host.is_empty() {
            return;
        }
        let mut target_host = req_host.clone();
        let mut domain_wide = false;
        for attr in parts {
            let attr = attr.trim();
            if let Some((k, v)) = attr.split_once('=')
                && k.trim().eq_ignore_ascii_case("domain")
            {
                let candidate = normalize_host(v);
                if !candidate.is_empty() && host_matches(&req_host, &candidate, true) {
                    target_host = candidate;
                    domain_wide = true;
                }
            }
        }
        if let Ok(mut guard) = self.cookies.lock() {
            guard.insert(
                (target_host, name.to_owned()),
                CookieEntry {
                    value: value.trim().to_owned(),
                    domain_wide,
                },
            );
        }
    }

    /// Format the `Cookie` request header for `request_host`, emitting only cookies whose
    /// scope matches `request_host`.
    pub fn header_value_for_host(&self, request_host: &str) -> Option<String> {
        let req_host = normalize_host(request_host);
        let guard = self.cookies.lock().ok()?;
        let mut matched: BTreeMap<&str, &str> = BTreeMap::new();
        // Domain-wide cookies first so exact host-only cookies take precedence.
        for ((c_host, c_name), entry) in guard.iter() {
            if entry.domain_wide && host_matches(&req_host, c_host, true) {
                matched.insert(c_name.as_str(), entry.value.as_str());
            }
        }
        for ((c_host, c_name), entry) in guard.iter() {
            if !entry.domain_wide && c_host == &req_host {
                matched.insert(c_name.as_str(), entry.value.as_str());
            }
        }
        if matched.is_empty() {
            return None;
        }
        let pairs: Vec<String> = matched.iter().map(|(k, v)| format!("{k}={v}")).collect();
        Some(pairs.join("; "))
    }
}

fn load_roots(include_system_files: bool) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    // Always include Mozilla/WebPKI root CAs so HTTPS works in minimal images
    // like `debian:bookworm-slim` without `ca-certificates`.
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    if include_system_files {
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
                break;
            }
        }
    }
    roots
}

fn origin_key(url: &Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_ascii_lowercase(),
        url.host_str().unwrap_or("").to_ascii_lowercase(),
        url.port_or_known_default(),
    )
}

fn retry_delay(raw: &str) -> Option<Duration> {
    let value = raw.trim();
    let wait = if let Ok(s) = value.parse::<u64>() {
        Duration::from_secs(s)
    } else {
        httpdate::parse_http_date(value)
            .ok()?
            .duration_since(std::time::SystemTime::now())
            .unwrap_or_default()
    };
    Some(wait.min(Duration::from_secs(30)))
}

type Probe = Arc<dyn Fn(Option<&HttpResponse>) + Send + Sync>;

#[derive(Clone)]
pub struct HttpClient {
    timeout: Duration,
    idle_timeout: Option<Duration>,
    tls: Arc<ClientConfig>,
    root_count: usize,
    retry_backoff: Duration,
    /// Stop reading a response body after this many bytes ([`DEFAULT_MAX_BODY`] unless set).
    max_body: Option<usize>,
    probe: Option<Probe>,
    pub(crate) desktop: bool,
    /// Explicit per-client proxy URL override (wins over env vars).
    proxy_override: Option<String>,
    /// Optional explicit proxy env snapshot (defaults to live process env when `None`).
    proxy_env: Option<crate::proxy::ProxyEnv>,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new(DEFAULT_TIMEOUT)
    }
}

impl HttpClient {
    pub fn new(req_timeout: Duration) -> Self {
        Self::build(req_timeout, true, DEFAULT_RETRY_BACKOFF)
    }

    /// Build an `HttpClient` using ONLY embedded `webpki-roots` (no system CA files read).
    /// Useful for testing HTTPS root availability in minimal container images.
    pub fn with_webpki_roots_only(req_timeout: Duration) -> Self {
        Self::build(req_timeout, false, DEFAULT_RETRY_BACKOFF)
    }

    /// Report each login check response synchronously, without retrying.
    pub fn single_attempt(
        mut self,
        probe: impl Fn(Option<&HttpResponse>) + Send + Sync + 'static,
    ) -> Self {
        self.probe = Some(Arc::new(probe));
        self
    }

    pub(crate) fn checking(&self) -> bool {
        self.probe.is_some()
    }

    /// Desktop uses one retry budget per read, including endpoints accessed via POST.
    pub fn desktop_reads(mut self) -> Self {
        self.desktop = true;
        self.with_max_body(8 << 20)
    }

    pub(crate) fn manages_retries(&self) -> bool {
        self.desktop || self.checking()
    }

    /// Build an `HttpClient` trusting an additional PEM root CA certificate (for local TLS tests).
    #[allow(deprecated)]
    pub fn with_extra_pem_ca(req_timeout: Duration, pem: &[u8]) -> Result<Self, HttpError> {
        let mut roots = load_roots(false);
        let mut cursor = pem;
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_reader_iter(&mut cursor)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| HttpError::Tls(format!("invalid PEM CA: {e}")))?;
        for cert in certs {
            let _ = roots.add(cert);
        }
        let root_count = roots.len();
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Self {
            timeout: req_timeout,
            idle_timeout: None,
            tls: Arc::new(config),
            root_count,
            retry_backoff: DEFAULT_RETRY_BACKOFF,
            max_body: Some(DEFAULT_MAX_BODY),
            probe: None,
            desktop: false,
            proxy_override: None,
            proxy_env: None,
        })
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Override per-request timeout on a cloned client.
    pub fn with_timeout(mut self, req_timeout: Duration) -> Self {
        self.timeout = req_timeout;
        self
    }

    /// Override per-chunk idle read timeout while streaming a response body.
    pub fn with_idle_timeout(mut self, idle: Duration) -> Self {
        self.idle_timeout = Some(idle);
        self
    }

    /// Set an explicit proxy URL for this client (overrides `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`).
    pub fn with_proxy(mut self, proxy_url: impl Into<String>) -> Self {
        self.proxy_override = Some(proxy_url.into());
        self
    }

    /// Override the proxy environment snapshot (used in deterministic tests without mutating env).
    pub fn with_proxy_env(mut self, env: crate::proxy::ProxyEnv) -> Self {
        self.proxy_env = Some(env);
        self
    }

    /// Override retry backoff (useful in tests to avoid sleeping seconds).
    pub fn with_retry_backoff(mut self, backoff: Duration) -> Self {
        self.retry_backoff = backoff;
        self
    }

    pub fn retry_backoff(&self) -> Duration {
        self.retry_backoff
    }

    /// Read at most `max` bytes of each response body while it streams, then drop the
    /// connection (Go `io.LimitReader`): the body is cut to `max` bytes, so a caller that
    /// asks for its limit plus one sees an oversized answer without buffering all of it.
    pub fn with_max_body(mut self, max: usize) -> Self {
        self.max_body = Some(max);
        self
    }

    /// Number of trusted root CA certificates loaded into the TLS store.
    pub fn root_cert_count(&self) -> usize {
        self.root_count
    }

    #[allow(deprecated)]
    fn build(req_timeout: Duration, include_system_files: bool, retry_backoff: Duration) -> Self {
        let roots = load_roots(include_system_files);
        let root_count = roots.len();
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
        Self {
            timeout: req_timeout,
            idle_timeout: None,
            tls: Arc::new(config),
            root_count,
            retry_backoff,
            max_body: Some(DEFAULT_MAX_BODY),
            probe: None,
            desktop: false,
            proxy_override: None,
            proxy_env: None,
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

    /// Connect only to this validated IP. Keep the URL host for HTTP and TLS.
    /// Redirects would escape the pin, so this always makes one request.
    pub async fn get_pinned(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        address: std::net::IpAddr,
    ) -> Result<HttpResponse, HttpError> {
        let url = Url::parse(url).map_err(|e| HttpError::InvalidUrl(e.to_string()))?;
        timeout(
            self.timeout,
            self.send_once(Method::GET, &url, headers, None, None, Some(address)),
        )
        .await
        .map_err(|_| HttpError::Timeout)?
    }

    /// GET with `_retry` (2 retries on transient network errors with exponential backoff).
    pub async fn get_with_retry(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        cookies: Option<&CookieJar>,
        follow_redirects: bool,
    ) -> Result<HttpResponse, HttpError> {
        if self.manages_retries() {
            return self.get(url, headers, cookies, follow_redirects).await;
        }
        retry_transient(DEFAULT_RETRY_COUNT, self.retry_backoff, || {
            self.send(Method::GET, url, headers, None, cookies, follow_redirects)
        })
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

    pub async fn post_bytes(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
    ) -> Result<HttpResponse, HttpError> {
        self.send(
            Method::POST,
            url,
            headers,
            Some(Bytes::from(body)),
            None,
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
        if self.desktop && !self.checking() {
            let target = Url::parse(url).map_err(|e| HttpError::InvalidUrl(e.to_string()))?;
            let path = target.path();
            let repeatable = (method == Method::GET && !path.ends_with("/rotate_xsrf"))
                || (method == Method::POST
                    && matches!(path, "/api/balance" | "/api/device/status"));
            if repeatable {
                for attempt in 0..2 {
                    let result = self
                        .send_request(
                            method.clone(),
                            url,
                            headers,
                            body.clone(),
                            cookies,
                            follow_redirects,
                        )
                        .await;
                    let after = match &result {
                        Ok(r) if r.status == 429 || r.status >= 500 => {
                            r.header("retry-after").and_then(retry_delay)
                        }
                        Err(e) if e.is_transient() => None,
                        _ => return result,
                    };
                    let wait = after.unwrap_or_else(|| {
                        Duration::from_millis((500 << attempt) + fastrand::u64(0..500))
                    });
                    sleep(wait).await;
                }
            }
        }
        let result = self
            .send_request(method, url, headers, body, cookies, follow_redirects)
            .await;
        if let Some(probe) = &self.probe {
            probe(result.as_ref().ok());
        }
        result
    }

    async fn send_request(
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
        let mut current_cookies = cookies;
        let mut current_headers: Vec<(String, String)> = headers
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let orig_path = current_url.path().to_owned();

        for _ in 0..6 {
            let header_refs: Vec<(&str, &str)> = current_headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let resp = timeout(
                self.timeout,
                self.send_once(
                    current_method.clone(),
                    &current_url,
                    &header_refs,
                    current_body.clone(),
                    current_cookies,
                    None,
                ),
            )
            .await
            .map_err(|_| HttpError::Timeout)??;

            if follow_redirects
                && matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = resp.header("location")
                && let Ok(next) = current_url.join(loc)
            {
                if origin_key(&next) != origin_key(&current_url) {
                    current_headers.retain(|(k, _)| {
                        !k.eq_ignore_ascii_case("authorization")
                            && !k.eq_ignore_ascii_case("cookie")
                    });
                    current_cookies = None;
                }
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
        pinned: Option<std::net::IpAddr>,
    ) -> Result<HttpResponse, HttpError> {
        let scheme = url.scheme();
        let host = url
            .host_str()
            .ok_or_else(|| HttpError::InvalidUrl("missing host".into()))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| HttpError::InvalidUrl("unsupported scheme".into()))?;

        // Resolve outbound proxy: pinned connections must never silently bypass the pin through a
        // proxy, so combining a pinned address with an explicit proxy is refused.
        let proxy_url = if pinned.is_some() {
            if self.proxy_override.is_some() {
                return Err(HttpError::InvalidUrl(
                    "cannot combine pinned IP address with explicit proxy".into(),
                ));
            }
            None
        } else if let Some(explicit) = self.proxy_override.as_deref() {
            Some(explicit.to_owned())
        } else {
            let env = self
                .proxy_env
                .clone()
                .unwrap_or_else(crate::proxy::ProxyEnv::from_process_env);
            if env.invalid_utf8 {
                return Err(HttpError::InvalidUrl("invalid proxy URL".into()));
            }
            env.resolve_for(url)
        };
        let parsed_proxy = match proxy_url.as_deref() {
            Some(raw) => Some(crate::proxy::ParsedProxy::parse(raw)?),
            None => None,
        };

        let is_plain_http_via_http_proxy = scheme == "http"
            && parsed_proxy.as_ref().is_some_and(|p| {
                matches!(
                    p.scheme,
                    crate::proxy::ProxyScheme::Http | crate::proxy::ProxyScheme::Https
                )
            });

        let stream: crate::proxy::TransportStream = match parsed_proxy.as_ref() {
            None => {
                let addr = format!("{host}:{port}");
                let tcp = match pinned {
                    Some(ip) => TcpStream::connect((ip, port)).await,
                    None => TcpStream::connect(&addr).await,
                }
                .map_err(|e| HttpError::Connect(e.to_string()))?;
                crate::proxy::TransportStream::Tcp(tcp)
            }
            Some(proxy) => match proxy.scheme {
                crate::proxy::ProxyScheme::Socks5 | crate::proxy::ProxyScheme::Socks5h => {
                    crate::proxy::connect_socks5(proxy, host, port).await?
                }
                crate::proxy::ProxyScheme::Http | crate::proxy::ProxyScheme::Https => {
                    if scheme == "https" {
                        crate::proxy::connect_http_tunnel(proxy, host, port, &self.tls).await?
                    } else {
                        crate::proxy::dial_http_proxy(proxy, &self.tls).await?
                    }
                }
            },
        };

        let uri: Uri = if is_plain_http_via_http_proxy {
            url.as_str()
                .parse()
                .map_err(|e: http::uri::InvalidUri| HttpError::InvalidUrl(e.to_string()))?
        } else {
            let path_and_query = match url.query() {
                Some(q) => format!("{}?{q}", url.path()),
                None => url.path().to_owned(),
            };
            path_and_query
                .parse()
                .map_err(|e: http::uri::InvalidUri| HttpError::InvalidUrl(e.to_string()))?
        };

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
        // As 3.x did. A provider can name its own, which replaces this one.
        req_headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
        if is_plain_http_via_http_proxy
            && let Some(auth) = parsed_proxy
                .as_ref()
                .and_then(crate::proxy::ParsedProxy::basic_auth_header)
            && let Ok(val) = HeaderValue::from_str(&auth)
        {
            req_headers.insert(http::header::PROXY_AUTHORIZATION, val);
        }
        for &(k, v) in headers {
            match (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                (Ok(name), Ok(val)) => {
                    req_headers.insert(name, val);
                }
                _ => {
                    eprintln!("Dropping invalid HTTP request header '{k}'");
                }
            }
        }
        if let Some(jar) = cookies
            && let Some(cookie_str) = jar.header_value_for_host(host)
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
            let server_name = ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
                .map_err(|e| HttpError::Tls(e.to_string()))?;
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
            let bytes = read_body(res.into_body(), self.max_body, self.idle_timeout).await?;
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
            let bytes = read_body(res.into_body(), self.max_body, self.idle_timeout).await?;
            (status, hdrs, bytes)
        };

        let mut header_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, value) in &resp_headers {
            if let Ok(text) = value.to_str() {
                if name == SET_COOKIE
                    && let Some(jar) = cookies
                {
                    jar.absorb_set_cookie_for_host(host, text);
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

/// The most read of one answer unless [`HttpClient::with_max_body`] says otherwise. Provider
/// answers are far smaller; this only keeps a broken one from filling the memory.
pub const DEFAULT_MAX_BODY: usize = 32 << 20;

/// Read a response body, stopping once `max` bytes are in hand when a cap is set,
/// and enforcing `idle_timeout` per frame when set.
async fn read_body(
    mut body: hyper::body::Incoming,
    max: Option<usize>,
    idle_timeout: Option<Duration>,
) -> Result<Bytes, HttpError> {
    if max.is_none() && idle_timeout.is_none() {
        return Ok(body
            .collect()
            .await
            .map_err(|e| HttpError::Protocol(e.to_string()))?
            .to_bytes());
    }
    let mut out = Vec::new();
    let limit = max.unwrap_or(usize::MAX);
    while out.len() < limit {
        let next = match idle_timeout {
            Some(idle) => timeout(idle, body.frame())
                .await
                .map_err(|_| HttpError::Timeout)?,
            None => body.frame().await,
        };
        let Some(frame) = next else {
            break;
        };
        let frame = frame.map_err(|e| HttpError::Protocol(e.to_string()))?;
        if let Ok(data) = frame.into_data() {
            let take = data.len().min(limit - out.len());
            out.extend_from_slice(&data[..take]);
        }
    }
    Ok(Bytes::from(out))
}
