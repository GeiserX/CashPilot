//! Optional CAPTCHA on the sign-in page, ported from 3.x `app/captcha.py`.
//!
//! Off unless `CASHPILOT_CAPTCHA_PROVIDER` names a provider. Then the login
//! page shows that provider's widget, and `POST /login` asks the provider to
//! confirm the token after the rate limit and before the password check
//! (`app/routers/auth.py:161-175`). Every failure while checking a token fails
//! closed. A provider with a key missing or still a placeholder is refused by
//! `check` and at startup (`cashpilot_config::check::server`), as 3.x
//! `check_startup` refuses it.
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use cashpilot_collectors_live::HttpClient;
use cashpilot_config::{CaptchaProvider, ServerSettings, secrets::Secret};

/// How long one siteverify call may take (`VERIFY_TIMEOUT_SECONDS`).
pub const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// At most one "no CAPTCHA answer" log line per this many seconds
/// (`MISSING_LOG_INTERVAL_SECONDS`).
pub const MISSING_LOG_INTERVAL: Duration = Duration::from_secs(600);

/// One provider, as in 3.x `PROVIDERS` (`app/captcha.py:79-118`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provider {
    pub name: &'static str,
    pub label: &'static str,
    pub script_url: &'static str,
    pub widget_class: &'static str,
    /// The form field the widget fills with the token.
    pub response_field: &'static str,
    pub verify_url: &'static str,
    /// Send `sitekey` to siteverify (hCaptcha secrets cover the whole account).
    pub send_sitekey: bool,
}

pub const TURNSTILE: Provider = Provider {
    name: "turnstile",
    label: "Cloudflare Turnstile",
    script_url: "https://challenges.cloudflare.com/turnstile/v0/api.js",
    widget_class: "cf-turnstile",
    response_field: "cf-turnstile-response",
    verify_url: "https://challenges.cloudflare.com/turnstile/v0/siteverify",
    send_sitekey: false,
};

pub const HCAPTCHA: Provider = Provider {
    name: "hcaptcha",
    label: "hCaptcha",
    script_url: "https://js.hcaptcha.com/1/api.js",
    widget_class: "h-captcha",
    response_field: "h-captcha-response",
    verify_url: "https://api.hcaptcha.com/siteverify",
    send_sitekey: true,
};

pub const RECAPTCHA: Provider = Provider {
    name: "recaptcha",
    label: "Google reCAPTCHA v2",
    script_url: "https://www.google.com/recaptcha/api.js",
    widget_class: "g-recaptcha",
    response_field: "g-recaptcha-response",
    verify_url: "https://www.google.com/recaptcha/api/siteverify",
    send_sitekey: false,
};

pub fn provider(kind: CaptchaProvider) -> Provider {
    match kind {
        CaptchaProvider::Turnstile => TURNSTILE,
        CaptchaProvider::Hcaptcha => HCAPTCHA,
        CaptchaProvider::Recaptcha => RECAPTCHA,
    }
}

/// A working configuration (3.x `Config`). `verify_url` is the provider's
/// own; tests point it at a local mock.
#[derive(Clone)]
pub struct Config {
    pub provider: Provider,
    pub site_key: String,
    pub secret_key: Secret,
    pub verify_url: String,
    pub client: HttpClient,
}

impl Config {
    pub fn new(provider: Provider, site_key: String, secret_key: Secret) -> Self {
        Self {
            provider,
            site_key,
            secret_key,
            verify_url: provider.verify_url.to_owned(),
            client: HttpClient::new(VERIFY_TIMEOUT),
        }
    }

    /// The configuration the settings ask for. `None` means off. `check`
    /// refuses a provider without both keys, so settings that reach here with
    /// a provider and a missing key never start; this still returns an error
    /// for them so the caller can refuse rather than run without the check.
    pub fn from_settings(settings: &ServerSettings) -> Result<Option<Self>, String> {
        let Some(kind) = settings.captcha_provider else {
            return Ok(None);
        };
        let provider = provider(kind);
        // 3.x strips both keys (app/captcha.py), so surrounding whitespace never reaches
        // the provider.
        match (&settings.captcha_site_key, &settings.captcha_secret_key) {
            (Some(site), Some(secret))
                if !site.trim().is_empty() && !secret.expose().trim().is_empty() =>
            {
                Ok(Some(Self::new(
                    provider,
                    site.trim().to_owned(),
                    Secret::new(secret.expose().trim().to_owned()),
                )))
            }
            _ => Err(format!(
                "CASHPILOT_CAPTCHA_PROVIDER is {} but a CAPTCHA key is missing",
                provider.name
            )),
        }
    }
}

static INSTALLED: OnceLock<Option<Arc<Config>>> = OnceLock::new();

/// Set the process's CAPTCHA once, at startup, before the routers serve
/// (3.x `configure()` at import). A second call is ignored.
pub fn install(config: Option<Config>) {
    match &config {
        Some(cfg) => eprintln!("Sign-in CAPTCHA is on: {}.", cfg.provider.label),
        None => eprintln!("Sign-in CAPTCHA is off."),
    }
    let _ = INSTALLED.set(config.map(Arc::new));
}

/// The working configuration, or `None` when the CAPTCHA is off.
pub fn installed() -> Option<Arc<Config>> {
    INSTALLED.get().cloned().flatten()
}

/// Why a check failed, as 3.x `Result.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// No token sent.
    Missing,
    /// The provider said no.
    Rejected,
    /// No answer we could use.
    Unavailable,
}

impl Outcome {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "missing",
            Self::Rejected => "rejected",
            Self::Unavailable => "unavailable",
        }
    }

    /// The sign-in page translates these keys in the request locale
    /// (app/routers/auth.py, _CAPTCHA_ERRORS).
    pub(crate) fn error_key(self) -> Option<&'static str> {
        match self {
            Self::Ok => None,
            Self::Missing | Self::Rejected => Some("auth.captcha.retry"),
            Self::Unavailable => Some("auth.captcha.unavailable"),
        }
    }
}

/// Ask the provider whether `token` is a solved challenge. Fails closed
/// (`app/captcha.py:verify`).
pub async fn verify(cfg: &Config, token: Option<&str>, remote_ip: Option<&str>) -> Outcome {
    let Some(token) = token.filter(|t| !t.trim().is_empty()) else {
        log_missing(cfg);
        return Outcome::Missing;
    };
    let mut fields: Vec<(&str, &str)> =
        vec![("secret", cfg.secret_key.expose()), ("response", token)];
    if cfg.provider.send_sitekey {
        fields.push(("sitekey", cfg.site_key.as_str()));
    }
    if let Some(ip) = remote_ip.filter(|ip| ip.parse::<std::net::IpAddr>().is_ok()) {
        fields.push(("remoteip", ip));
    }
    let label = cfg.provider.label;
    let resp = match cfg
        .client
        .post_form(&cfg.verify_url, &[], &fields, None)
        .await
    {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!(
                "{label} siteverify could not be reached: {}.",
                error_kind(&err)
            );
            return Outcome::Unavailable;
        }
    };
    if resp.status != 200 {
        eprintln!("{label} siteverify answered HTTP {}.", resp.status);
        return Outcome::Unavailable;
    }
    let Ok(body) = serde_json::from_slice::<serde_json::Value>(&resp.body) else {
        eprintln!("{label} siteverify could not be reached: ValueError.");
        return Outcome::Unavailable;
    };
    let Some(body) = body.as_object() else {
        eprintln!("{label} siteverify answered something other than a JSON object.");
        return Outcome::Unavailable;
    };
    if body.get("success") == Some(&serde_json::Value::Bool(true)) {
        return Outcome::Ok;
    }
    let codes: Vec<String> = match body.get("error-codes") {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .map(|c| match c {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    };
    let codes = if codes.is_empty() {
        "no error code".to_owned()
    } else {
        codes.join(", ")
    };
    eprintln!("Sign-in CAPTCHA rejected by {label}: {codes}.");
    Outcome::Rejected
}

/// The error's kind only, never the URL or a token.
fn error_kind(err: &cashpilot_collectors_live::HttpError) -> &'static str {
    use cashpilot_collectors_live::HttpError;
    match err {
        HttpError::InvalidUrl(_) => "InvalidUrl",
        HttpError::Connect(_) => "ConnectError",
        HttpError::Tls(_) => "TlsError",
        HttpError::Protocol(_) => "ProtocolError",
        HttpError::Timeout => "TimeoutException",
    }
}

static MISSING_LOGGED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Say, at most once per interval, that a sign-in came without an answer
/// (`app/captcha.py:_log_missing`).
fn log_missing(cfg: &Config) {
    let now = Instant::now();
    {
        let mut last = MISSING_LOGGED_AT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.is_some_and(|at| now.duration_since(at) < MISSING_LOG_INTERVAL) {
            return;
        }
        *last = Some(now);
    }
    eprintln!(
        "A sign-in arrived with no {} answer, so it was refused. If people cannot sign in, the browser \
         may be blocking the widget script (a content blocker, or no internet access), or \
         CASHPILOT_CAPTCHA_SITE_KEY may be wrong for this host name. Logged at most once every {} minutes.",
        cfg.provider.label,
        MISSING_LOG_INTERVAL.as_secs() / 60
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// One-shot mock siteverify: reads the full request (headers and the
    /// Content-Length body), sends it back on the channel, answers `reply`.
    fn mock(status: u16, body: &'static str) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head_end, len) = loop {
                let n = sock.read(&mut chunk).unwrap();
                assert!(n > 0, "client closed before the request ended");
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map(|v| v.trim().parse::<usize>().unwrap())
                        .unwrap_or(0);
                    break (pos + 4, len);
                }
            };
            while buf.len() < head_end + len {
                let n = sock.read(&mut chunk).unwrap();
                assert!(n > 0, "client closed before the body ended");
                buf.extend_from_slice(&chunk[..n]);
            }
            tx.send(String::from_utf8_lossy(&buf).into_owned()).unwrap();
            let reason = if status == 200 { "OK" } else { "Error" };
            let reply = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(reply.as_bytes()).unwrap();
        });
        (format!("http://{addr}/siteverify"), rx)
    }

    fn secret() -> Secret {
        Secret::new(["unit", "-", "secret", "-", "value"].concat())
    }

    fn config(provider: Provider, url: String) -> Config {
        let mut cfg = Config::new(provider, "site-id".into(), secret());
        cfg.verify_url = url;
        cfg.client = HttpClient::new(Duration::from_secs(5));
        cfg
    }

    fn form(request: &str) -> Vec<(String, String)> {
        let body = request.split("\r\n\r\n").nth(1).unwrap();
        url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect()
    }

    #[test]
    // Pins the provider constants to the 3.x values; the lint objects to
    // comparing constants, which is the point of this test.
    #[allow(clippy::assertions_on_constants)]
    fn providers_match_3x() {
        assert_eq!(TURNSTILE.response_field, "cf-turnstile-response");
        assert_eq!(
            TURNSTILE.verify_url,
            "https://challenges.cloudflare.com/turnstile/v0/siteverify"
        );
        assert_eq!(HCAPTCHA.response_field, "h-captcha-response");
        assert_eq!(HCAPTCHA.verify_url, "https://api.hcaptcha.com/siteverify");
        assert!(HCAPTCHA.send_sitekey && !TURNSTILE.send_sitekey && !RECAPTCHA.send_sitekey);
        assert_eq!(RECAPTCHA.response_field, "g-recaptcha-response");
        assert_eq!(
            RECAPTCHA.verify_url,
            "https://www.google.com/recaptcha/api/siteverify"
        );
        assert_eq!(VERIFY_TIMEOUT, Duration::from_secs(10));
    }

    #[tokio::test]
    async fn success_true_passes_and_sends_3x_fields() {
        let (url, rx) = mock(200, r#"{"success": true}"#);
        let cfg = config(HCAPTCHA, url);
        let out = verify(&cfg, Some("tok"), Some("203.0.113.7")).await;
        assert_eq!(out, Outcome::Ok);
        let req = rx.recv().unwrap();
        assert!(req.starts_with("POST /siteverify "), "{req}");
        let fields = form(&req);
        let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("secret"), Some(secret().expose().to_owned()));
        assert_eq!(get("response").as_deref(), Some("tok"));
        assert_eq!(get("sitekey").as_deref(), Some("site-id"));
        assert_eq!(get("remoteip").as_deref(), Some("203.0.113.7"));
    }

    #[tokio::test]
    async fn no_sitekey_for_turnstile_and_no_remoteip_when_not_an_ip() {
        let (url, rx) = mock(200, r#"{"success": true}"#);
        let cfg = config(TURNSTILE, url);
        assert_eq!(
            verify(&cfg, Some("tok"), Some("unknown")).await,
            Outcome::Ok
        );
        let fields = form(&rx.recv().unwrap());
        assert!(
            fields
                .iter()
                .all(|(k, _)| k != "sitekey" && k != "remoteip")
        );
    }

    #[tokio::test]
    async fn fails_closed() {
        for (status, body, want) in [
            (
                200,
                r#"{"success": false, "error-codes": ["invalid-input-response"]}"#,
                Outcome::Rejected,
            ),
            (200, r#"{"success": "true"}"#, Outcome::Rejected),
            (200, r#"{}"#, Outcome::Rejected),
            (200, r#"[true]"#, Outcome::Unavailable),
            (200, "not json", Outcome::Unavailable),
            (500, r#"{"success": true}"#, Outcome::Unavailable),
            (302, r#"{"success": true}"#, Outcome::Unavailable),
        ] {
            let (url, _rx) = mock(status, body);
            let cfg = config(RECAPTCHA, url);
            assert_eq!(
                verify(&cfg, Some("tok"), None).await,
                want,
                "{status} {body}"
            );
        }
    }

    #[tokio::test]
    async fn blank_token_is_missing_without_a_call() {
        // Nothing listens on this URL: a call would come back Unavailable.
        let cfg = config(TURNSTILE, "http://127.0.0.1:9/siteverify".into());
        assert_eq!(verify(&cfg, None, None).await, Outcome::Missing);
        assert_eq!(verify(&cfg, Some("  "), None).await, Outcome::Missing);
    }

    #[tokio::test]
    async fn unreachable_provider_is_unavailable() {
        // A provider that accepts and closes without an answer: a transport error on every
        // OS, with no wait on a closed port (slow to refuse on Windows).
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/siteverify", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = std::io::Read::read(&mut stream, &mut buf);
            }
        });
        let cfg = config(TURNSTILE, url);
        assert_eq!(verify(&cfg, Some("tok"), None).await, Outcome::Unavailable);
    }
}
