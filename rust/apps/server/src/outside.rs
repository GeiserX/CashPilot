//! The only upstream boundary used by the interactive routes.
pub use crate::ip_checks::Settings;
use async_trait::async_trait;
use cashpilot_collectors_live::{ClaimOutcome, EndpointOverrides, HttpClient, providers};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
type Config = BTreeMap<String, String>;

#[derive(Debug)]
pub enum Failure {
    Unavailable,
    RateLimited(i64),
}
#[async_trait]
pub trait Client: Send + Sync {
    async fn reward(
        &self,
        slug: &str,
        config: &Config,
        check: bool,
    ) -> Result<ClaimOutcome, Failure>;
    async fn nodes(&self, slug: &str, config: &Config) -> Result<Vec<Value>, Failure>;
    async fn download(&self, url: &str) -> Result<Vec<u8>, Failure>;
    async fn lookup(&self, id: &str, ip: &str, key: &str) -> Result<Value, Failure>;
}
const SYSTEM_CA_BUNDLES: [&str; 4] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/cert.pem",
    "/etc/ssl/ca-bundle.pem",
];

fn download_roots_from(
    ssl_cert_file: Option<&str>,
    system_bundles: &[&str],
) -> rustls::RootCertStore {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let mut roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let mut candidates = Vec::new();
    if let Some(file) = ssl_cert_file
        && !file.trim().is_empty()
    {
        candidates.push(file.to_owned());
    }
    for path in system_bundles {
        candidates.push((*path).to_owned());
    }
    for path in candidates {
        if std::path::Path::new(&path).is_file()
            && let Ok(certs) = CertificateDer::pem_file_iter(&path)
        {
            for cert in certs.flatten() {
                let _ = roots.add(cert);
            }
            break;
        }
    }
    roots
}

/// Embedded Mozilla root store plus `SSL_CERT_FILE` / system CA bundle,
/// matching `crates/collectors-live/src/transport.rs`.
pub fn download_roots() -> rustls::RootCertStore {
    let env_file = std::env::var("SSL_CERT_FILE").ok();
    download_roots_from(env_file.as_deref(), &SYSTEM_CA_BUNDLES)
}

/// Build the production `reqwest` downloader with an explicit `ring` rustls
/// `ClientConfig` and the provided root store.
#[allow(deprecated)]
pub fn download_client_with_roots(
    secure: bool,
    roots: rustls::RootCertStore,
) -> Result<reqwest::Client, Failure> {
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| Failure::Unavailable)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let builder = crate::worker_proxy::apply_outbound_proxy(
        reqwest::Client::builder().tls_backend_preconfigured(tls),
        cashpilot_collectors_live::proxy::ProxyEnv::from_process_env(),
    )
    .map_err(|_| Failure::Unavailable)?;
    builder
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::custom(move |a| {
            if a.previous().len() >= 20 || secure && a.url().scheme() != "https" {
                a.stop()
            } else {
                a.follow()
            }
        }))
        .build()
        .map_err(|_| Failure::Unavailable)
}

/// Build the production `reqwest` downloader using the embedded `webpki-roots`.
pub fn download_client(secure: bool) -> Result<reqwest::Client, Failure> {
    download_client_with_roots(secure, download_roots())
}

/// Download a network table using the production client builder and the given
/// root store, rejecting HTTPS-to-HTTP downgrades and bodies over 64 MiB.
pub async fn download_with_roots(
    url: &str,
    roots: rustls::RootCertStore,
) -> Result<Vec<u8>, Failure> {
    let secure = url.to_ascii_lowercase().starts_with("https:");
    let client = download_client_with_roots(secure, roots)?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|_| Failure::Unavailable)?;
    if !resp.status().is_success() {
        return Err(Failure::Unavailable);
    }
    read_capped(resp, 64 * 1024 * 1024)
        .await
        .map_err(|_| Failure::Unavailable)
}

#[derive(Debug)]
pub(crate) enum ReadError {
    TooLarge,
    Transport(reqwest::Error),
}

/// Read an answer into memory, and stop with an error once it passes `max` bytes.
pub(crate) async fn read_capped(
    mut resp: reqwest::Response,
    max: usize,
) -> Result<Vec<u8>, ReadError> {
    let mut buf = vec![];
    while let Some(chunk) = resp.chunk().await.map_err(ReadError::Transport)? {
        if buf.len() + chunk.len() > max {
            return Err(ReadError::TooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// The largest JSON answer read from a block explorer.
pub(crate) const MAX_EXPLORER_ANSWER: usize = 8 * 1024 * 1024;

/// [`read_capped`] and parse a block explorer's answer.
pub(crate) async fn explorer_json(resp: reqwest::Response) -> Option<Value> {
    let body = read_capped(resp, MAX_EXPLORER_ANSWER).await.ok()?;
    serde_json::from_slice(&body).ok()
}

#[derive(Default)]
pub struct Live {
    endpoints: EndpointOverrides,
}

impl Live {
    pub fn with_endpoints(endpoints: EndpointOverrides) -> Self {
        Self { endpoints }
    }
}

#[async_trait]
impl Client for Live {
    async fn reward(
        &self,
        slug: &str,
        config: &Config,
        check: bool,
    ) -> Result<ClaimOutcome, Failure> {
        let adapter = providers::claim_adapter(slug, config).ok_or(Failure::Unavailable)?;
        let http = HttpClient::new(Duration::from_secs(30));
        Ok(if check {
            adapter.status(&http, &self.endpoints).await
        } else {
            adapter.claim(&http, &self.endpoints).await
        })
    }
    async fn nodes(&self, slug: &str, config: &Config) -> Result<Vec<Value>, Failure> {
        providers::per_node(
            slug,
            config,
            &HttpClient::new(Duration::from_secs(30)),
            &self.endpoints,
        )
        .await
        .ok_or(Failure::Unavailable)
    }
    async fn download(&self, url: &str) -> Result<Vec<u8>, Failure> {
        download_with_roots(url, download_roots()).await
    }
    async fn lookup(&self, id: &str, ip: &str, key: &str) -> Result<Value, Failure> {
        let http = HttpClient::new(Duration::from_secs(if id == "custom_url" { 3 } else { 5 }));
        let escaped: String = url::form_urlencoded::byte_serialize(ip.as_bytes()).collect();
        let response = match id {
            "proxycheck" => {
                let mut url = format!("https://proxycheck.io/v3/{escaped}");
                if !key.is_empty() {
                    url.push('?');
                    url.push_str(
                        &url::form_urlencoded::Serializer::new(String::new())
                            .append_pair("key", key)
                            .finish(),
                    );
                }
                http.get(&url, &[], None, false).await
            }
            "ipapi_is" => {
                http.post_json(
                    "https://api.ipapi.is",
                    &[],
                    &json!({"q":ip,"key":key}),
                    None,
                )
                .await
            }
            "abuseipdb" => {
                http.get(
                    &format!(
                        "https://api.abuseipdb.com/api/v2/check?ipAddress={escaped}&maxAgeInDays=90"
                    ),
                    &[("Key", key), ("Accept", "application/json")],
                    None,
                    false,
                )
                .await
            }
            "custom_url" => {
                let url = key.replace("{ip}", &escaped);
                if !url::Url::parse(&url).is_ok_and(|u| u.scheme() == "https" && u.host().is_some())
                {
                    return Err(Failure::Unavailable);
                }
                http.get(&url, &[], None, false).await
            }
            _ => return Err(Failure::Unavailable),
        }
        .map_err(|_| Failure::Unavailable)?;
        if response.status == 429 {
            let now = Utc::now().timestamp();
            let raw = response.header("retry-after").unwrap_or_default().trim();
            let seconds = raw
                .parse::<u64>()
                .ok()
                .map(|s| s.min(86400) as i64)
                .or_else(|| {
                    DateTime::parse_from_rfc2822(raw)
                        .ok()
                        .map(|d| d.timestamp() - now)
                })
                .unwrap_or_else(|| 86400 - now.rem_euclid(86400));
            return Err(Failure::RateLimited(seconds.clamp(60, 86400)));
        }
        if !(200..300).contains(&response.status) {
            return Err(Failure::Unavailable);
        }
        Ok(response.json())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn answer(body: Vec<u8>) -> reqwest::Response {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(move || async move { body });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = crate::worker_routes::chains::chain_http_client(false).unwrap();
        client.get(url).send().await.unwrap()
    }

    #[tokio::test]
    async fn an_answer_is_read_whole_up_to_its_limit_only() {
        let body = vec![b'x'; 300_000];
        let read = read_capped(answer(body.clone()).await, body.len()).await;
        assert_eq!(read.unwrap(), body);
        let read = read_capped(answer(body.clone()).await, body.len() - 1).await;
        assert!(matches!(read, Err(ReadError::TooLarge)));

        let mut json = b"{\"ok\":1}".to_vec();
        json.resize(MAX_EXPLORER_ANSWER, b' ');
        assert!(explorer_json(answer(json.clone()).await).await.is_some());
        json.push(b' ');
        assert!(explorer_json(answer(json).await).await.is_none());
    }

    /// The address lookup of the owner's choice would send the address in the clear.
    #[tokio::test]
    async fn an_own_lookup_address_without_https_is_never_asked() {
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        let app = axum::Router::new().fallback(move || async move {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            axum::Json(json!({"proxy": true}))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/{{ip}}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let answer = Live::default().lookup("custom_url", "8.8.8.8", &url).await;
        assert!(matches!(answer, Err(Failure::Unavailable)));
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    /// An https address may not pass the address on to a plain one either.
    #[tokio::test]
    async fn an_own_lookup_address_that_points_to_a_plain_one_is_not_followed() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const CHILD: &str = "CASHPILOT_TEST_LOOKUP_REDIRECT_URL";

        // The client reads its trusted roots from the environment, so it runs in a child process.
        if let Ok(url) = std::env::var(CHILD) {
            let answer = Live::default().lookup("custom_url", "8.8.8.8", &url).await;
            assert!(matches!(answer, Err(Failure::Unavailable)));
            return;
        }

        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let plain = axum::Router::new().fallback(move || async move {
            count.fetch_add(1, Relaxed);
            axum::Json(json!({"proxy": true}))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}/8.8.8.8", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, plain).await.unwrap() });

        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let ca = params.self_signed(&ca_key).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let leaf = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()])
            .unwrap()
            .signed_by(&key, &ca, &ca_key)
            .unwrap();
        #[allow(deprecated)]
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/{{ip}}", listener.local_addr().unwrap());
        let secure = tokio::spawn(async move {
            let accept = tokio::time::timeout(Duration::from_secs(60), listener.accept());
            let (tcp, _) = accept.await.expect("the child never asked").unwrap();
            let mut conn = acceptor.accept(tcp).await.unwrap();
            let mut seen = vec![0; 4096];
            let n = conn.read(&mut seen).await.unwrap();
            let answer = format!(
                "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            conn.write_all(answer.as_bytes()).await.unwrap();
            let _ = conn.shutdown().await;
            String::from_utf8_lossy(&seen[..n]).into_owned()
        });

        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("ca.pem");
        std::fs::write(&bundle, ca.pem()).unwrap();
        let out = tokio::task::spawn_blocking(move || {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "outside::tests::an_own_lookup_address_that_points_to_a_plain_one_is_not_followed"])
                .env("SSL_CERT_FILE", bundle)
                .env(CHILD, url)
                // The lowercase name wins, so one from outside would send this to a proxy.
                .env("NO_PROXY", "127.0.0.1")
                .env("no_proxy", "127.0.0.1")
                .output()
        })
        .await
        .unwrap()
        .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        // The child passes with a refused certificate too.
        let seen = secure.await.unwrap();
        assert!(seen.starts_with("GET /8.8.8.8 "), "{seen}");
        assert_eq!(asked.load(Relaxed), 0);
    }

    #[test]
    fn system_ca_bundle_is_loaded_when_ssl_cert_file_is_unset() {
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let key = rcgen::KeyPair::generate().unwrap();
        let ca = params.self_signed(&key).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("system-ca.pem");
        std::fs::write(&bundle, ca.pem()).unwrap();

        let base = download_roots_from(None, &[]);
        let with_sys = download_roots_from(None, &[bundle.to_str().unwrap()]);
        assert_eq!(
            with_sys.len(),
            base.len() + 1,
            "system CA bundle must add its certificate next to embedded webpki roots"
        );
    }
}
