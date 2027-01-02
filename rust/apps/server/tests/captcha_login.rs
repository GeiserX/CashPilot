//! The sign-in CAPTCHA on `POST /login` (3.x app/routers/auth.py:161-175):
//! after the rate limit, before the password, fail closed. One process-wide
//! configuration, as in 3.x, so this file installs it once against a local
//! mock siteverify that reads each full request.
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode, header},
};
use cashpilot_collectors_live::HttpClient;
use cashpilot_config::secrets::Secret;
use cashpilot_server::{
    captcha,
    router::{ServerRouterConfig, build_routers},
};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use tower::ServiceExt;

/// Tokens the mock received, in order.
static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
static INSTALL: OnceLock<()> = OnceLock::new();

fn password() -> String {
    format!("{}{}{}!", "Strong", "Pass", 123)
}

fn wrong_password() -> String {
    format!("{}-{}", "w".repeat(12), 9)
}

/// A siteverify mock: `good-*` succeeds, `down-*` answers HTTP 500, anything
/// else is rejected.
fn start_mock() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for sock in listener.incoming() {
            let Ok(mut sock) = sock else { continue };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head_end, len) = loop {
                let n = sock.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break (usize::MAX, 0);
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (pos + 4, len);
                }
            };
            if head_end == usize::MAX {
                continue;
            }
            while buf.len() < head_end + len {
                let n = sock.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let body = &buf[head_end.min(buf.len())..];
            let token = url::form_urlencoded::parse(body)
                .find(|(k, _)| k == "response")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            SEEN.lock().unwrap().push(token.clone());
            let (status, reply) = if token.starts_with("good-") {
                ("200 OK", r#"{"success": true}"#)
            } else if token.starts_with("down-") {
                ("500 Error", r#"{"success": true}"#)
            } else {
                (
                    "200 OK",
                    r#"{"success": false, "error-codes": ["invalid-input-response"]}"#,
                )
            };
            let out = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = sock.write_all(out.as_bytes());
        }
    });
    format!("http://{addr}/siteverify")
}

fn install() {
    INSTALL.get_or_init(|| {
        let mut cfg = captcha::Config::new(
            captcha::TURNSTILE,
            "site-id-for-tests".into(),
            Secret::new(["test", "-", "verify", "-", "value"].concat()),
        );
        cfg.verify_url = start_mock();
        cfg.client = HttpClient::new(Duration::from_secs(5));
        captcha::install(Some(cfg));
    });
}

struct Env {
    _dir: tempfile::TempDir,
    app: axum::Router,
}

fn setup() -> Env {
    install();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password(&password()).unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
    });
    let routers = build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new(["captcha", "-", "session", "-", "0123456789abcdef"].concat()),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
            fleet: None,
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    Env {
        _dir: dir,
        app: routers.ui,
    }
}

async fn login(env: &Env, peer: [u8; 4], pw: &str, token: Option<&str>) -> (StatusCode, String) {
    let mut body = format!("username=owner&password={pw}");
    if let Some(token) = token {
        body.push_str(&format!("&cf-turnstile-response={token}"));
    }
    let mut req = Request::post("/login")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((peer, 50000))));
    let resp = env.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn seen(token: &str) -> usize {
    SEEN.lock().unwrap().iter().filter(|t| *t == token).count()
}

#[tokio::test]
async fn login_page_shows_the_widget() {
    let env = setup();
    let mut req = Request::get("/login").body(Body::empty()).unwrap();
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 1, 0, 1], 50000))));
    let resp = env.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let policy = resp.headers()[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(policy.contains("frame-src 'self' https://challenges.cloudflare.com;"));
    assert!(!policy.contains("hcaptcha.com"));
    let html =
        String::from_utf8_lossy(&to_bytes(resp.into_body(), 1 << 20).await.unwrap()).into_owned();
    let nonce = html
        .split_once(r#"nonce=""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    assert!(policy.contains(&format!("'nonce-{nonce}'")));
    assert!(
        html.contains(r#"class="cf-turnstile" data-sitekey="site-id-for-tests""#),
        "{html}"
    );
    assert!(
        html.contains(r#"src="https://challenges.cloudflare.com/turnstile/v0/api.js""#),
        "{html}"
    );
}

/// The provider's origins are for the page with its widget, never for the rest of the UI.
#[tokio::test]
async fn only_the_sign_in_form_gets_the_widget_and_its_origins() {
    let env = setup();
    let request = |path: &str, form: Option<String>, cookie: &str| {
        let method = if form.is_some() { "POST" } else { "GET" };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::COOKIE, cookie)
            .body(Body::from(form.unwrap_or_default()))
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([10, 1, 0, 20], 50000))));
        env.app.clone().oneshot(request)
    };
    let sign_in = |pw: String, token: &str| {
        let form = format!("username=owner&password={pw}&cf-turnstile-response={token}");
        request("/login", Some(form), "")
    };
    let policy = |response: &axum::response::Response| {
        response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .to_owned()
    };
    // The page after a failed check or a wrong password needs the widget again.
    for (token, status) in [
        ("bad-page", StatusCode::BAD_REQUEST),
        ("good-page", StatusCode::UNAUTHORIZED),
    ] {
        let again = sign_in(wrong_password(), token).await.unwrap();
        assert_eq!(again.status(), status);
        assert!(policy(&again).contains("challenges.cloudflare.com"));
        let html = to_bytes(again.into_body(), 1 << 20).await.unwrap();
        assert!(String::from_utf8_lossy(&html).contains("cp-captcha"));
    }
    let done = sign_in(password(), "good-page-2").await.unwrap();
    assert_eq!(done.status(), StatusCode::SEE_OTHER);
    let cookie = done.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    for (path, status) in [
        ("/register", StatusCode::OK),
        ("/login", StatusCode::SEE_OTHER),
        ("/settings", StatusCode::OK),
        ("/static/js/delegate.js", StatusCode::OK),
    ] {
        let page = request(path, None, &cookie).await.unwrap();
        assert_eq!(page.status(), status, "{path}");
        let policy = policy(&page);
        assert!(!policy.contains("challenges.cloudflare.com"), "{path}");
        assert!(!policy.contains("frame-src"), "{path}");
        let body = to_bytes(page.into_body(), 4 << 20).await.unwrap();
        assert!(
            !String::from_utf8_lossy(&body).contains("cp-captcha"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn no_token_is_refused_before_the_password() {
    let env = setup();
    // The right password still does not sign in without a token.
    let (status, html) = login(&env, [10, 1, 0, 2], &password(), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{html}");
    assert!(
        html.contains("Complete the CAPTCHA check and try again."),
        "{html}"
    );
}

#[tokio::test]
async fn rejected_token_is_refused_even_with_the_right_password() {
    let env = setup();
    let (status, html) = login(&env, [10, 1, 0, 3], &password(), Some("bad-r1")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{html}");
    assert!(
        html.contains("Complete the CAPTCHA check and try again."),
        "{html}"
    );
    assert_eq!(seen("bad-r1"), 1);
}

#[tokio::test]
async fn provider_down_fails_closed() {
    let env = setup();
    let (status, html) = login(&env, [10, 1, 0, 4], &password(), Some("down-d1")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{html}");
    assert!(html.contains("could not be completed"), "{html}");
    assert_eq!(seen("down-d1"), 1);
}

#[tokio::test]
async fn solved_token_then_the_password_decides() {
    let env = setup();
    let (status, html) = login(&env, [10, 1, 0, 5], &wrong_password(), Some("good-w1")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{html}");
    let (status, html) = login(&env, [10, 1, 0, 5], &password(), Some("good-s1")).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
    assert_eq!(seen("good-w1") + seen("good-s1"), 2);
}

#[tokio::test]
async fn rate_limit_comes_before_the_provider_call() {
    let env = setup();
    for _ in 0..5 {
        let (status, _) = login(&env, [10, 1, 0, 6], &password(), Some("bad-l1")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // A failed CAPTCHA still counts as an attempt; the sixth never reaches the provider.
    let (status, html) = login(&env, [10, 1, 0, 6], &password(), Some("bad-l2")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{html}");
    assert_eq!(seen("bad-l1"), 5);
    assert_eq!(seen("bad-l2"), 0);
}

#[tokio::test]
async fn auth_i18n_captcha_denials_use_request_language() {
    let env = setup();
    for (token, message) in [
        (
            "bad-es",
            "Completa la verificación CAPTCHA y vuelve a intentarlo.",
        ),
        (
            "down-es",
            "No se pudo completar la verificación CAPTCHA. Vuelve a intentarlo en un momento.",
        ),
    ] {
        let request = Request::post("/login")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ACCEPT_LANGUAGE, "es")
            .body(Body::from(format!(
                "username=owner&password=x&cf-turnstile-response={token}"
            )))
            .unwrap();
        let response = env.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        assert!(
            String::from_utf8_lossy(&body).contains(message),
            "{message}"
        );
    }
}

#[tokio::test]
async fn multipart_login_verifies_captcha_identically() {
    let env = setup();
    let boundary = "----CaptchaMultipartBoundary99";
    let build = |pw: &str, token: Option<&str>| {
        let mut out = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"username\"\r\n\r\nowner\r\n\
             --{boundary}\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n{pw}\r\n"
        );
        if let Some(tok) = token {
            out.push_str(&format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"cf-turnstile-response\"\r\n\r\n{tok}\r\n"
            ));
        }
        out.push_str(&format!("--{boundary}--\r\n"));
        out
    };
    let send = |peer: [u8; 4], body: String| {
        let app = env.app.clone();
        async move {
            let mut req = Request::post("/login")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap();
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((peer, 50000))));
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };

    // Missing token -> 400 before password check.
    let (st, html) = send([10, 1, 0, 7], build(&password(), None)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{html}");
    assert!(
        html.contains("Complete the CAPTCHA check and try again."),
        "{html}"
    );

    // Rejected token -> 400 and siteverify saw it.
    let (st, html) = send([10, 1, 0, 8], build(&password(), Some("bad-mp1"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{html}");
    assert_eq!(seen("bad-mp1"), 1);

    // Valid token + valid password -> 303 See Other.
    let (st, html) = send([10, 1, 0, 9], build(&password(), Some("good-mp1"))).await;
    assert_eq!(st, StatusCode::SEE_OTHER, "{html}");
    assert_eq!(seen("good-mp1"), 1);
}
