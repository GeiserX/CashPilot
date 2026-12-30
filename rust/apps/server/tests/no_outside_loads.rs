//! No page of the server loads anything from another host: not the HTML, not
//! the styles and scripts it names, and not by permission of the policy header.
//! The one exception is the sign-in CAPTCHA, off unless the owner sets it up.
use std::{collections::BTreeSet, net::SocketAddr, sync::Arc};

use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use regex::Regex;
use serde_json::Value;
use tower::ServiceExt;

#[path = "common/outside_loads.rs"]
mod outside_loads;
use outside_loads::{outside_loads, outside_sources, prove_the_scan};

const PREFIX: &str = "/api/hassio_ingress/AbC123";

struct Env {
    _dir: tempfile::TempDir,
    app: axum::Router,
    cookie: Option<String>,
}

fn setup(with_owner: bool) -> Env {
    cashpilot_server::store_bridge::install_release("0.1.0");
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    if with_owner {
        let hash = hash_password(&format!("{}{}", "StrongPass", 1234)).unwrap();
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('alice', ?1, 'owner')",
                rusqlite::params![hash],
            )
            .unwrap();
        });
    }
    let routers = build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("outside-loads-test-secret-key-0123456789"),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
            fleet: None,
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: vec!["172.30.32.2/32".parse().unwrap()],
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    let cookie = with_owner.then(|| {
        let token = routers.auth.sessions.create_token(1, "alice", Role::Owner);
        // Under a proxy's path the session has a cookie name of its own.
        format!("cashpilot_session={token}; cashpilot_session_ingress={token}")
    });
    Env {
        _dir: dir,
        app: routers.ui,
        cookie,
    }
}

impl Env {
    /// A GET as the browser sends it, through the trusted proxy when `prefix` is set.
    async fn get(
        &self,
        path: &str,
        prefix: &str,
        signed_in: bool,
        extra: &[(&str, &str)],
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let peer: SocketAddr = "172.30.32.2:50000".parse().unwrap();
        let mut request = Request::get(path)
            .header(header::HOST, "testserver")
            .extension(ConnectInfo(peer));
        if !prefix.is_empty() {
            request = request.header("x-ingress-path", prefix);
        }
        if let Some(cookie) = self.cookie.as_ref().filter(|_| signed_in) {
            request = request.header(header::COOKIE, cookie);
        }
        for (key, value) in extra {
            request = request.header(*key, *value);
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 8 * 1024 * 1024).await.unwrap().to_vec();
        (parts.status, parts.headers, bytes)
    }
}

/// Every route that answers a page, from the route inventory.
fn page_routes() -> Vec<String> {
    let pages: Vec<String> = include_str!("../../../compat/http/routes.jsonl")
        .lines()
        .flat_map(|line| serde_json::from_str::<serde_json::Map<String, Value>>(line).unwrap())
        .filter(|(_, row)| row["response_class"] == "HTMLResponse")
        .filter_map(|(key, _)| key.strip_prefix("server GET ").map(str::to_owned))
        .collect();
    assert_eq!(pages.len(), 11, "{pages:?}");
    pages
}

/// Checks one answer and returns its body as text.
fn check(label: &str, headers: &HeaderMap, body: Vec<u8>) -> String {
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert_eq!(
        outside_sources(policy),
        Vec::<&str>::new(),
        "{label} policy"
    );
    let text = String::from_utf8(body).unwrap();
    assert_eq!(outside_loads(&text), Vec::<String>::new(), "{label}");
    text
}

#[test]
fn the_scan_finds_outside_loads() {
    prove_the_scan();
}

#[tokio::test]
async fn every_page_loads_only_files_this_server_has() {
    let new = setup(false);
    let env = setup(true);
    let file = Regex::new(r#"<(?:link|script|img)\s[^>]*\b(?:href|src)="([^"]+)""#).unwrap();
    let font = Regex::new(r"url\(\.\./([^)]+)\)").unwrap();
    for prefix in ["", PREFIX] {
        let mut files = BTreeSet::new();
        for path in page_routes() {
            // First-run pages need a server with no account, the sign-in page no session.
            let first_run = matches!(path.as_str(), "/onboarding" | "/register");
            let server = if first_run { &new } else { &env };
            let (status, headers, body) = server.get(&path, prefix, path != "/login", &[]).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
            let html = check(&path, &headers, body);
            for name in ["fonts.css", "style.css"] {
                let link = format!(r#"<link rel="stylesheet" href="{prefix}/static/css/{name}"#);
                assert!(html.contains(&link), "{path} misses {link}");
            }
            files.extend(file.captures_iter(&html).map(|hit| hit[1].to_owned()));
        }
        assert!(
            files.contains(&format!(
                "{prefix}/static/vendor/chart.js/chart.umd.js?v=v0.1.0"
            )),
            "{files:?}"
        );
        for path in files {
            assert!(path.starts_with(&format!("{prefix}/")), "{path}");
            let (status, headers, body) = env.get(&path, prefix, false, &[]).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            let text = check(&path, &headers, body);
            if !path.contains("/css/fonts.css") {
                continue;
            }
            // The style names each font relative to itself, so the prefix stays.
            let fonts: Vec<_> = font
                .captures_iter(&text)
                .map(|hit| hit[1].to_owned())
                .collect();
            assert_eq!(fonts.len(), 18);
            for name in fonts {
                let path = format!("{prefix}/static/{name}");
                let (status, headers, body) = env
                    .get(&path, prefix, false, &[("accept-encoding", "gzip")])
                    .await;
                assert_eq!(status, StatusCode::OK, "{path}");
                assert_eq!(headers[header::CONTENT_TYPE], "font/woff2");
                // woff2 is already compressed.
                assert!(!headers.contains_key(header::CONTENT_ENCODING));
                assert!(body.starts_with(b"wOF2"), "{path}");
                let tag = headers[header::ETAG].to_str().unwrap();
                let (status, _, body) = env
                    .get(&path, prefix, false, &[("if-none-match", tag)])
                    .await;
                assert_eq!(
                    (status, body.len()),
                    (StatusCode::NOT_MODIFIED, 0),
                    "{path}"
                );
            }
        }
    }
}

/// The sources too, so a load inside a branch that no test renders fails as well.
#[test]
fn no_template_static_file_or_translation_names_an_outside_load() {
    use cashpilot_bundled_assets::{locales, page_templates, static_files};
    let text = static_files()
        .iter()
        .filter(|(path, _)| !path.ends_with(".woff2"));
    let mut seen = 0;
    for (path, bytes) in page_templates().iter().chain(locales()).chain(text) {
        let text = std::str::from_utf8(bytes).unwrap_or_else(|_| panic!("{path} is not text"));
        assert_eq!(outside_loads(text), Vec::<String>::new(), "{path}");
        seen += 1;
    }
    assert!(seen > 45, "{seen}");
}

#[tokio::test]
async fn the_chart_script_is_cached_for_its_release() {
    let env = setup(false);
    let path = "/static/vendor/chart.js/chart.umd.js";
    let (_, headers, body) = env.get(&format!("{path}?v=v0.1.0"), "", false, &[]).await;
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        headers[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );
    // The bytes of dist/chart.umd.js in the npm package chart.js 4.4.8.
    assert_eq!(
        hex::encode(ring::digest::digest(&ring::digest::SHA256, &body)),
        "e4cf4d144b222634f2e64ff707cd57b953f8de4b65b231cd5ac6bde114648e4d"
    );
}
