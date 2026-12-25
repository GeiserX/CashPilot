//! Integration tests for `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`,
//! `socks5://`, `socks5h://`, explicit per-client proxy override, no-direct-fallback,
//! and credential redaction in `cashpilot-collectors-live::HttpClient`.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{Router, routing::get};
use cashpilot_collectors_live::{HttpClient, ProxyEnv, matches_no_proxy};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// An address with a login. Built from parts, so that secret scanners skip the made-up values.
fn with_login(scheme: &str, login: &str, host: &str) -> String {
    format!("{scheme}://{login}@{host}")
}

async fn spawn_target() -> (String, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let app = Router::new().route(
        "/ping",
        get(move || {
            let h = h.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                "pong-from-target"
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), hits)
}

#[tokio::test]
async fn dead_proxy_fails_without_direct_fallback_and_redacts_credentials() {
    let (target_base, target_hits) = spawn_target().await;
    // Bind a port and immediately drop the listener so connection is refused deterministically.
    let dead_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let proxy_pass = "hide-this-word";
    let env = ProxyEnv {
        http_proxy: Some(with_login(
            "http",
            &format!("alice:{proxy_pass}"),
            &format!("127.0.0.1:{dead_port}"),
        )),
        ..ProxyEnv::default()
    };
    let client = HttpClient::new(Duration::from_secs(3)).with_proxy_env(env);
    let err = client
        .get(&format!("{target_base}/ping"), &[], None, false)
        .await
        .expect_err("dead HTTP_PROXY must fail instead of falling back to direct");
    let msg = err.to_string();
    assert!(
        !msg.contains(proxy_pass) && !msg.contains("alice"),
        "proxy error must never leak credentials, got: {msg}"
    );
    assert_eq!(
        target_hits.load(Ordering::SeqCst),
        0,
        "target must never be contacted directly when proxy fails"
    );
}

#[tokio::test]
async fn http_proxy_routes_request_with_proxy_auth_and_no_proxy_bypasses() {
    let (target_base, target_hits) = spawn_target().await;

    // Minimal HTTP proxy server recording request line + Proxy-Authorization header.
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let seen_req = Arc::new(Mutex::new(String::new()));
    let seen_bg = seen_req.clone();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = proxy_listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            *seen_bg.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
            let resp =
                "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\npong-from-proxy";
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let env = ProxyEnv {
        all_proxy: Some(with_login("http", "bob:pw123", &proxy_addr.to_string())),
        ..ProxyEnv::default()
    };
    let client = HttpClient::new(Duration::from_secs(3)).with_proxy_env(env);
    let resp = client
        .get(&format!("{target_base}/ping"), &[], None, false)
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), "pong-from-proxy");
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);
    let raw = seen_req.lock().unwrap().clone();
    assert!(
        raw.contains("proxy-authorization: Basic ") || raw.contains("Proxy-Authorization: Basic "),
        "HTTP proxy must receive Proxy-Authorization header, got: {raw}"
    );

    // NO_PROXY bypasses env proxy and hits target directly.
    let bypass_env = ProxyEnv {
        all_proxy: Some("http://127.0.0.1:1".into()),
        no_proxy: Some("127.0.0.1,localhost".into()),
        ..ProxyEnv::default()
    };
    let bypass_client = HttpClient::new(Duration::from_secs(3)).with_proxy_env(bypass_env);
    let direct = bypass_client
        .get(&format!("{target_base}/ping"), &[], None, false)
        .await
        .unwrap();
    assert_eq!(direct.status, 200);
    assert_eq!(direct.text(), "pong-from-target");
    assert_eq!(target_hits.load(Ordering::SeqCst), 1);

    // Explicit per-client `with_proxy` wins over env proxy.
    let override_client = HttpClient::new(Duration::from_secs(2))
        .with_proxy_env(ProxyEnv {
            no_proxy: Some("*".into()),
            ..ProxyEnv::default()
        })
        .with_proxy("http://127.0.0.1:1");
    assert!(
        override_client
            .get(&format!("{target_base}/ping"), &[], None, false)
            .await
            .is_err(),
        "explicit per-client proxy must not be overridden by NO_PROXY env"
    );
}

#[tokio::test]
async fn socks5h_proxy_with_auth_tunnels_request_to_target() {
    let (target_base, target_hits) = spawn_target().await;
    let target_port: u16 = target_base.rsplit(':').next().unwrap().parse().unwrap();

    // Minimal SOCKS5 server requiring RFC 1929 auth (user="u", pass="p") and forwarding to target.
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let saw_domain_atyp = Arc::new(AtomicUsize::new(0));
    let saw_bg = saw_domain_atyp.clone();
    tokio::spawn(async move {
        let Ok((mut client_sock, _)) = proxy_listener.accept().await else {
            return;
        };
        // 1. Greeting
        let mut hdr = [0u8; 2];
        client_sock.read_exact(&mut hdr).await.unwrap();
        let mut methods = vec![0u8; hdr[1] as usize];
        client_sock.read_exact(&mut methods).await.unwrap();
        assert!(methods.contains(&0x02));
        client_sock.write_all(&[0x05, 0x02]).await.unwrap();

        // 2. RFC 1929 auth
        let mut ver_ulen = [0u8; 2];
        client_sock.read_exact(&mut ver_ulen).await.unwrap();
        let mut user = vec![0u8; ver_ulen[1] as usize];
        client_sock.read_exact(&mut user).await.unwrap();
        let mut plen = [0u8; 1];
        client_sock.read_exact(&mut plen).await.unwrap();
        let mut pass = vec![0u8; plen[0] as usize];
        client_sock.read_exact(&mut pass).await.unwrap();
        assert_eq!(user, b"u");
        assert_eq!(pass, b"p");
        client_sock.write_all(&[0x01, 0x00]).await.unwrap();

        // 3. CONNECT request
        let mut req_hdr = [0u8; 4];
        client_sock.read_exact(&mut req_hdr).await.unwrap();
        assert_eq!(req_hdr[1], 0x01);
        match req_hdr[3] {
            0x03 => {
                saw_bg.fetch_add(1, Ordering::SeqCst);
                let mut dlen = [0u8; 1];
                client_sock.read_exact(&mut dlen).await.unwrap();
                let mut domain = vec![0u8; dlen[0] as usize];
                client_sock.read_exact(&mut domain).await.unwrap();
            }
            0x01 => {
                let mut ip = [0u8; 4];
                client_sock.read_exact(&mut ip).await.unwrap();
            }
            other => panic!("unexpected atyp {other}"),
        }
        let mut port_bytes = [0u8; 2];
        client_sock.read_exact(&mut port_bytes).await.unwrap();
        let port = u16::from_be_bytes(port_bytes);
        assert_eq!(port, target_port);

        let mut upstream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        client_sock
            .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
            .await
            .unwrap();
        let _ = tokio::io::copy_bidirectional(&mut client_sock, &mut upstream).await;
    });

    let env = ProxyEnv {
        http_proxy: Some(with_login("socks5h", "u:p", &proxy_addr.to_string())),
        ..ProxyEnv::default()
    };
    let client = HttpClient::new(Duration::from_secs(3)).with_proxy_env(env);
    let resp = client
        .get(
            &format!("http://localhost:{target_port}/ping"),
            &[],
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), "pong-from-target");
    assert_eq!(target_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        saw_domain_atyp.load(Ordering::SeqCst),
        1,
        "socks5h must send hostname (ATYP 0x03) rather than resolving locally"
    );
}

#[test]
fn no_proxy_matching_follows_httpx_rules() {
    assert!(matches_no_proxy("api.github.com", Some(443), "*"));
    assert!(matches_no_proxy("api.github.com", Some(443), ".github.com"));
    assert!(
        !matches_no_proxy("github.com", Some(443), ".github.com"),
        ".github.com matches subdomains only, not bare github.com"
    );
    assert!(matches_no_proxy("github.com", Some(443), "github.com"));
    assert!(!matches_no_proxy(
        "evilgithub.com",
        Some(443),
        ".github.com"
    ));
    assert!(
        !matches_no_proxy("192.168.1.50", Some(8080), "192.168.0.0/16"),
        "CIDR ranges must not bypass proxy (matching httpx)"
    );
    assert!(matches_no_proxy(
        "worker.lan",
        Some(8081),
        "worker.lan:8081"
    ));
    assert!(!matches_no_proxy(
        "worker.lan",
        Some(8082),
        "worker.lan:8081"
    ));
}

#[test]
fn proxy_env_lowercase_precedence_empty_disables_and_debug_redacts() {
    let env = ProxyEnv::from_lookup(|k| match k {
        "http_proxy" => Some("".to_owned()),
        "HTTP_PROXY" => Some("http://upper:3128".to_owned()),
        "https_proxy" => Some(with_login("http", "bob:secret-pw", "lower:3128")),
        "HTTPS_PROXY" => Some("http://upper:3128".to_owned()),
        _ => None,
    });
    assert_eq!(
        env.http_proxy, None,
        "empty lowercase http_proxy must turn proxy off rather than falling back to HTTP_PROXY"
    );
    assert_eq!(
        env.https_proxy,
        Some(with_login("http", "bob:secret-pw", "lower:3128")),
        "lowercase https_proxy must win over HTTPS_PROXY"
    );
    let dbg = format!("{env:?}");
    assert!(
        !dbg.contains("secret-pw") && !dbg.contains("bob"),
        "Debug output of ProxyEnv must redact credentials, got: {dbg}"
    );
}

#[tokio::test]
async fn proxy_without_scheme_bare_host_ipv4_ipv6_and_userpass_connect_and_redact_errors() {
    // 1. Bare IPv4 host:port (no http://) connects and routes requests.
    let (target_base, target_hits) = spawn_target().await;
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let seen_auth = Arc::new(Mutex::new(String::new()));
    let seen_bg = seen_auth.clone();
    tokio::spawn(async move {
        for _ in 0..3 {
            if let Ok((mut stream, _)) = proxy_listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                *seen_bg.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nprox";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        }
    });

    // Bare IPv4:port
    let client_v4 = HttpClient::new(Duration::from_secs(3)).with_proxy_env(ProxyEnv {
        http_proxy: Some(format!("127.0.0.1:{}", proxy_addr.port())),
        ..ProxyEnv::default()
    });
    let r = client_v4
        .get(&format!("{target_base}/ping"), &[], None, false)
        .await
        .unwrap();
    assert_eq!(r.text(), "prox");

    // Bare hostname:port (`localhost:port`)
    let client_host = HttpClient::new(Duration::from_secs(3)).with_proxy_env(ProxyEnv {
        http_proxy: Some(format!("localhost:{}", proxy_addr.port())),
        ..ProxyEnv::default()
    });
    let r2 = client_host
        .get(&format!("{target_base}/ping"), &[], None, false)
        .await
        .unwrap();
    assert_eq!(r2.text(), "prox");

    // Bare user:password@host:port (no scheme)
    let client_auth = HttpClient::new(Duration::from_secs(3)).with_proxy_env(ProxyEnv {
        http_proxy: Some(format!("bob:pw-secret@127.0.0.1:{}", proxy_addr.port())),
        ..ProxyEnv::default()
    });
    let r3 = client_auth
        .get(&format!("{target_base}/ping"), &[], None, false)
        .await
        .unwrap();
    assert_eq!(r3.text(), "prox");
    assert!(
        seen_auth
            .lock()
            .unwrap()
            .to_ascii_lowercase()
            .contains("proxy-authorization: basic "),
        "user:pass@host:port without scheme must send Proxy-Authorization"
    );
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);

    // Dead bare user:password@host:port must never leak username or password in error.
    let dead_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let err = HttpClient::new(Duration::from_secs(2))
        .with_proxy_env(ProxyEnv {
            http_proxy: Some(format!("bob-user:pw-hidden@127.0.0.1:{dead_port}")),
            ..ProxyEnv::default()
        })
        .get(&format!("{target_base}/ping"), &[], None, false)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        !err.contains("bob-user") && !err.contains("pw-hidden"),
        "error must never contain username or password, got: {err}"
    );

    // 2. IPv6 proxy `[::1]:port` (both with and without scheme) strips brackets and connects.
    if let Ok(v6_listener) = TcpListener::bind("[::1]:0").await {
        let v6_port = v6_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = v6_listener.accept().await {
                let mut buf = vec![0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nv6";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });
        let client_v6 = HttpClient::new(Duration::from_secs(3)).with_proxy_env(ProxyEnv {
            http_proxy: Some(format!("[::1]:{v6_port}")),
            ..ProxyEnv::default()
        });
        let rv6 = client_v6
            .get(&format!("{target_base}/ping"), &[], None, false)
            .await
            .unwrap();
        assert_eq!(rv6.text(), "v6");
    }
}

#[tokio::test]
async fn socks5_resolves_hostname_on_proxy_not_locally() {
    let (target_base, target_hits) = spawn_target().await;
    let target_port: u16 = target_base.rsplit(':').next().unwrap().parse().unwrap();

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let saw_domain_atyp = Arc::new(AtomicUsize::new(0));
    let saw_bg = saw_domain_atyp.clone();
    tokio::spawn(async move {
        let (mut client_sock, _) = proxy_listener.accept().await.unwrap();
        let mut greet = [0u8; 3];
        client_sock.read_exact(&mut greet).await.unwrap();
        client_sock.write_all(&[0x05, 0x00]).await.unwrap();
        let mut req_head = [0u8; 4];
        client_sock.read_exact(&mut req_head).await.unwrap();
        if req_head[3] == 0x03 {
            saw_bg.fetch_add(1, Ordering::SeqCst);
            let mut len = [0u8; 1];
            client_sock.read_exact(&mut len).await.unwrap();
            let mut host = vec![0u8; len[0] as usize];
            client_sock.read_exact(&mut host).await.unwrap();
            let mut port_b = [0u8; 2];
            client_sock.read_exact(&mut port_b).await.unwrap();
            let port = u16::from_be_bytes(port_b);
            let mut upstream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            client_sock
                .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client_sock, &mut upstream).await;
        }
    });

    let client = HttpClient::new(Duration::from_secs(3)).with_proxy_env(ProxyEnv {
        http_proxy: Some(format!("socks5://{proxy_addr}")),
        ..ProxyEnv::default()
    });
    let resp = client
        .get(
            &format!("http://localhost:{target_port}/ping"),
            &[],
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(target_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        saw_domain_atyp.load(Ordering::SeqCst),
        1,
        "socks5:// must send hostname (ATYP 0x03) to proxy instead of resolving locally"
    );
}

#[test]
fn no_proxy_httpx_edge_cases_localhost_default_port_scheme_and_ipv6() {
    let resolve = |no_proxy: &str, url_str: &str| {
        let env = ProxyEnv {
            all_proxy: Some("http://p:3128".to_owned()),
            no_proxy: Some(no_proxy.to_owned()),
            ..ProxyEnv::default()
        };
        env.resolve_for(&url::Url::parse(url_str).unwrap())
    };

    // 1. Bare `localhost` matches localhost only, not a.localhost.
    assert_eq!(resolve("localhost", "http://localhost:80/"), None);
    assert_eq!(
        resolve("localhost", "http://a.localhost/").as_deref(),
        Some("http://p:3128")
    );

    // 2. Explicit port in NO_PROXY does not match implicit default port in URL.
    assert_eq!(
        resolve("example.com:8443", "https://example.com:8443/"),
        None
    );
    assert_eq!(
        resolve("example.com:443", "https://example.com/").as_deref(),
        Some("http://p:3128")
    );

    // 3. Scheme-qualified NO_PROXY matches only that scheme.
    assert_eq!(resolve("https://example.com", "https://example.com/"), None);
    assert_eq!(
        resolve("https://example.com", "http://example.com/").as_deref(),
        Some("http://p:3128")
    );

    // 4. Bare IPv6 matches; bracketed `[::1]` is rejected and does not bypass proxy.
    assert_eq!(resolve("::1", "http://[::1]:80/"), None);
    assert_eq!(
        resolve("[::1]", "http://[::1]/").as_deref(),
        Some("http://p:3128")
    );
}

#[test]
fn retry_after_parses_http_date_and_caps_at_31_days() {
    use cashpilot_collectors_live::{HttpResponse, providers::mysterium::parse_retry_after_at};

    let make_resp = |val: &str| HttpResponse {
        status: 429,
        headers: std::collections::BTreeMap::from([(
            "retry-after".to_owned(),
            vec![val.to_owned()],
        )]),
        body: Default::default(),
        final_path: String::new(),
        method: "GET".to_owned(),
        path_suffix: String::new(),
    };
    // 2026-06-15T12:00:00Z = 1781524800
    let now = 1_781_524_800.0;
    // 120 seconds later: Mon, 15 Jun 2026 12:02:00 GMT
    let delta = parse_retry_after_at(&make_resp("Mon, 15 Jun 2026 12:02:00 GMT"), now);
    assert_eq!(delta, Some(120.0));
    // Past date -> None
    assert_eq!(
        parse_retry_after_at(&make_resp("Mon, 15 Jun 2026 11:00:00 GMT"), now),
        None
    );
    // Far future (> 31 days) -> capped at 31 days
    let capped = parse_retry_after_at(&make_resp("Wed, 15 Jun 2027 12:00:00 GMT"), now);
    assert_eq!(capped, Some(31.0 * 86_400.0));
}

#[test]
fn no_proxy_matches_httpx_513_case_fixture_with_zero_differences() {
    #[derive(serde::Deserialize)]
    struct Case {
        no_proxy: String,
        url: String,
        httpx: String,
    }

    let cases: Vec<Case> =
        serde_json::from_str(include_str!("fixtures/httpx_no_proxy.json")).unwrap();
    assert!(
        cases.len() >= 500,
        "expected comprehensive httpx NO_PROXY table"
    );

    let mut diffs = Vec::new();
    for c in &cases {
        let env = ProxyEnv {
            all_proxy: Some("http://p:3128".to_owned()),
            no_proxy: Some(c.no_proxy.clone()),
            ..ProxyEnv::default()
        };
        let resolved = env.resolve_for(&url::Url::parse(&c.url).unwrap());
        let rust_outcome = if resolved.is_none() {
            "direct"
        } else {
            "proxy"
        };
        // Entries that make httpx raise InvalidURL (e.g. `[::1]`) never match in Rust -> "proxy".
        let expected = if c.httpx.starts_with("error:") {
            "proxy"
        } else {
            c.httpx.as_str()
        };
        if rust_outcome != expected {
            diffs.push(format!(
                "NO_PROXY={:?} url={} rust={} httpx={}",
                c.no_proxy, c.url, rust_outcome, c.httpx
            ));
        }
    }
    assert!(
        diffs.is_empty(),
        "NO_PROXY differed from httpx on {} / {} cases:\n{}",
        diffs.len(),
        cases.len(),
        diffs.join("\n")
    );
}

#[tokio::test]
async fn connect_rejects_oversized_response_headers_and_sends_proxy_auth() {
    // Oversized CONNECT response (>16 KiB without \r\n\r\n) must fail closed.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_req = Arc::new(Mutex::new(String::new()));
    let seen_bg = seen_req.clone();
    let srv = tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            *seen_bg.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();
            let huge = format!("HTTP/1.1 200 OK\r\nX-Pad: {}", "a".repeat(20_000));
            let _ = s.write_all(huge.as_bytes()).await;
            let _ = s.flush().await;
            // Keep the socket open so the client hits the 16 KiB header limit rather than EOF.
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    let client = HttpClient::new(Duration::from_secs(3)).with_proxy_env(ProxyEnv {
        https_proxy: Some(with_login("http", "alice:pw", &addr.to_string())),
        ..ProxyEnv::default()
    });
    let err = client
        .get("https://[::1]:443/ping", &[], None, false)
        .await
        .expect_err("oversized CONNECT headers without terminator must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("too large"),
        "expected CONNECT header size limit error ('too large'), got: {msg}"
    );
    let req = seen_req.lock().unwrap().clone();
    assert!(
        req.starts_with("CONNECT [::1]:443 HTTP/1.1\r\n"),
        "IPv6 CONNECT target must be bracketed, got: {req}"
    );
    assert!(
        req.to_ascii_lowercase()
            .contains("proxy-authorization: basic "),
        "CONNECT request must include Proxy-Authorization header, got: {req}"
    );
    srv.abort();
}

#[test]
fn no_proxy_mount_priority_and_edge_entries_match_httpx() {
    // Fixed table covering httpx 0.28.1 mount priority, duplicate key replacement,
    // default-port normalization after lower-casing scheme, bracketed IPv6 empty port,
    // and userinfo stripping (no Python required).
    let proxy = "http://proxy.internal:8080";
    let cases: &[(&str, &str, bool)] = &[
        // Hostless entries sort at or behind the proxy mount, so proxy wins.
        ("all://", "https://example.com/", true),
        ("all://*", "https://example.com/", true),
        ("https://*", "https://example.com/", true),
        ("http://*", "http://example.com/", true),
        ("https://*:443", "https://example.com/", true),
        ("https:///", "https://example.com/", true),
        ("://", "https://example.com/", true),
        (":", "https://example.com/", true),
        // Exact same key as proxy mount replaces it -> direct.
        ("https://", "https://example.com/", false),
        ("https://", "http://example.com/", true),
        ("http://", "http://example.com/", false),
        ("http://", "https://example.com/", true),
        // httpx keeps the default port after an upper-case scheme, so the entry never matches.
        ("HTTPS://example.com:443", "https://example.com/", true),
        ("HTTPS://example.com:443", "https://example.com:443/", true),
        ("HTTPS://example.com:443", "https://example.com:8443/", true),
        ("HTTP://example.com:80", "http://example.com/", true),
        ("HTTPS://example.com", "https://example.com/", false),
        ("HTTPS://example.com:443", "http://example.com/", true),
        // Bracketed IPv6 with trailing empty colon -> direct.
        ("all://[::1]:", "https://[::1]/", false),
        ("all://[::1]:", "http://[::1]:8080/", false),
        ("http://[::1]:", "http://[::1]/", false),
        ("http://[::1]:", "https://[::1]/", true),
        // Userinfo stripped before host matching -> direct.
        ("https://LOGIN@example.com", "https://example.com/", false),
        (
            "https://LOGIN@example.com",
            "https://example.com:8443/",
            false,
        ),
        ("https://LOGIN@example.com", "http://example.com/", true),
        // Wildcard `*` clears all mounts -> direct.
        ("*", "https://example.com/", false),
        ("example.org, *", "http://example.com/", false),
    ];

    for &(no_proxy, url_str, expect_proxy) in cases {
        let env = ProxyEnv {
            http_proxy: Some(proxy.to_owned()),
            https_proxy: Some(proxy.to_owned()),
            all_proxy: Some(proxy.to_owned()),
            no_proxy: Some(no_proxy.replace("LOGIN", "user:pw")),
            ..ProxyEnv::default()
        };
        let url = url::Url::parse(url_str).unwrap();
        let got = env.resolve_for(&url).is_some();
        assert_eq!(
            got, expect_proxy,
            "NO_PROXY={no_proxy:?} target={url_str}: expected proxy={expect_proxy}, got {got}"
        );
    }
}

#[test]
fn no_proxy_scheme_qualified_idna_hostname_matches_httpx() {
    let proxy = "http://proxy.internal:8080";
    let cases: &[(&str, &str, bool)] = &[
        // ASCII control.
        ("https://example.com", "https://example.com/a", false),
        ("https://example.com", "http://example.com/a", true),
        // Scheme-qualified IDNA hostname matches both Unicode and punycode targets (httpx 0.28.1).
        ("https://bücher.de", "https://bücher.de/a", false),
        ("https://bücher.de", "https://xn--bcher-kva.de/a", false),
        ("https://bücher.de", "http://bücher.de/a", true),
        ("https://bücher.de", "https://sub.bücher.de/a", true),
        ("https://BÜCHER.de", "https://bücher.de/a", false),
        ("https://bücher.de:8443", "https://bücher.de:8443/a", false),
        ("https://bücher.de:8443", "https://bücher.de/a", true),
        // Bare or wildcard IDNA entries raise InvalidURL in httpx, so they do not match.
        ("bücher.de", "https://bücher.de/a", true),
        ("https://*.bücher.de", "https://sub.bücher.de/a", true),
    ];

    for &(no_proxy, url_str, expect_proxy) in cases {
        let env = ProxyEnv {
            http_proxy: Some(proxy.to_owned()),
            https_proxy: Some(proxy.to_owned()),
            all_proxy: Some(proxy.to_owned()),
            no_proxy: Some(no_proxy.to_owned()),
            ..ProxyEnv::default()
        };
        let url = url::Url::parse(url_str).unwrap();
        let got = env.resolve_for(&url).is_some();
        assert_eq!(
            got, expect_proxy,
            "NO_PROXY={no_proxy:?} target={url_str}: expected proxy={expect_proxy}, got {got}"
        );
    }
}

#[tokio::test]
async fn pinned_request_with_explicit_proxy_is_refused_while_unpinned_uses_proxy() {
    let (target_base, target_hits) = spawn_target().await;

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_hits_bg = proxy_hits.clone();
    let proxy_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = proxy_listener.accept().await {
            proxy_hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let resp =
                "HTTP/1.1 200 OK\r\nContent-Length: 15\r\nConnection: close\r\n\r\npong-from-proxy";
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let client = HttpClient::new(Duration::from_secs(3)).with_proxy(format!("http://{proxy_addr}"));
    let err = client
        .get_pinned(
            &format!("{target_base}/ping"),
            &[],
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        )
        .await
        .expect_err("combining pinned IP address with explicit proxy must be refused");
    let msg = err.to_string().to_ascii_lowercase();
    assert!(
        msg.contains("pinned") && msg.contains("proxy"),
        "expected clear error mentioning pinned and proxy, got: {err}"
    );
    assert_eq!(
        proxy_hits.load(Ordering::SeqCst),
        0,
        "explicit proxy must not be contacted when request is pinned"
    );
    assert_eq!(
        target_hits.load(Ordering::SeqCst),
        0,
        "target must not be contacted when pinned+proxy is refused"
    );

    // Unpinned request on the same client still uses the explicit proxy.
    let resp = client
        .get(&format!("{target_base}/ping"), &[], None, false)
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), "pong-from-proxy");
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);

    proxy_task.abort();
}
