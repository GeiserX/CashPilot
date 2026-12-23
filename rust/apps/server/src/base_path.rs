//! app/base_path.py trusts the direct peer only. The proxy can strip its prefix
//! or forward it intact. Strip it once, before axum chooses a route.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Router,
    extract::{ConnectInfo, Request, State},
    http::{HeaderName, HeaderValue, Uri, header},
    middleware::{self, Next},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ipnet::IpNet;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;

const PERMISSIONS_POLICY: HeaderName = HeaderName::from_static("permissions-policy");

struct Policy {
    proxies: Vec<IpNet>,
    paths: Vec<String>,
    trust_proxy: bool,
}

/// The proxies come from the one settings parser (cashpilot-config), which
/// also accepts netmask spellings such as 10.0.0.0/255.0.0.0.
pub fn apply(routes: Router, proxies: Vec<IpNet>, metrics: bool) -> Router {
    apply_with_trust(routes, proxies, metrics, false)
}

pub fn apply_with_trust(
    routes: Router,
    proxies: Vec<IpNet>,
    metrics: bool,
    trust_proxy: bool,
) -> Router {
    let policy = Policy {
        proxies,
        paths: server_paths(metrics),
        trust_proxy,
    };
    Router::new()
        .fallback_service(routes)
        .layer(middleware::from_fn_with_state(Arc::new(policy), handle))
}

// Keep the Python application's routes reserved even before their handlers are ported.
// Both mounts own their entire subtree. All other parameters in this baseline
// occupy one whole segment.
fn server_paths(metrics: bool) -> Vec<String> {
    let mut paths = vec![
        "/api/version".to_owned(),
        "/api/earnings/accounts".to_owned(),
        "/api/earnings/accounts/preview".to_owned(),
        "/api/earnings/accounts/apply".to_owned(),
        "/api/star-prompt".to_owned(),
    ];
    #[cfg(feature = "demo")]
    paths.extend(crate::demo::paths().map(str::to_owned));
    for line in include_str!("../../../compat/http/routes.jsonl").lines() {
        let record: Value = serde_json::from_str(line).expect("invalid route fixture");
        let (key, route) = record.as_object().unwrap().iter().next().unwrap();
        let Some(server) = key.strip_prefix("server ") else {
            continue;
        };
        let (_, path) = server.split_once(' ').unwrap();
        if !metrics && path == "/metrics" {
            continue;
        }
        paths.push(match route["mount"].as_str() {
            Some(mount) => format!("{mount}/{{path:path}}"),
            None => path.to_owned(),
        });
    }
    paths.sort_unstable();
    paths.dedup();
    paths
}

fn clashes(prefix: &str, path: &str) -> bool {
    let mut segments = path.split('/');
    for part in prefix.split('/') {
        match segments.next() {
            Some("{path:path}") => return true,
            Some(pattern)
                if pattern == part || (pattern.starts_with('{') && pattern.ends_with('}')) => {}
            _ => return false,
        }
    }
    true
}

fn clean(raw: &str) -> Option<&str> {
    let prefix = raw.trim().trim_end_matches('/');
    if prefix.len() > 200
        || !prefix.strip_prefix('/')?.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
        })
    {
        return None;
    }
    Some(prefix)
}

impl Policy {
    fn prefix<'a>(&self, request: &'a Request) -> Option<&'a str> {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()?
            .0
            .ip();
        if !self.proxies.iter().any(|net| net.contains(&peer)) {
            return None;
        }
        let value = ["x-ingress-path", "x-forwarded-prefix"]
            .into_iter()
            .find_map(|name| request.headers().get_all(name).into_iter().next_back())?;
        let prefix = clean(value.to_str().ok()?)?;
        (!self.paths.iter().any(|path| clashes(prefix, path))).then_some(prefix)
    }
}

pub(super) fn prefix_location(response: &mut Response, prefix: &str) {
    if let Some(location) = response.headers_mut().get_mut(header::LOCATION) {
        let path = location
            .to_str()
            .ok()
            .filter(|value| value.starts_with('/'));
        if let Some(path) = path {
            let already_prefixed = path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'));
            if !already_prefixed {
                *location = HeaderValue::from_str(&format!("{prefix}{path}")).unwrap();
            }
        }
    }
}

async fn handle(State(policy): State<Arc<Policy>>, mut request: Request, next: Next) -> Response {
    let prefix = policy.prefix(&request).map(str::to_owned);
    if let Some(prefix) = &prefix {
        request
            .extensions_mut()
            .insert(cashpilot_server_auth::RequestBasePath(prefix.clone()));
        let uri = request.uri();
        if let Some(rest) = uri
            .path()
            .strip_prefix(prefix)
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        {
            let path = if rest.is_empty() { "/" } else { rest };
            let mut parts = uri.clone().into_parts();
            let target = match uri.query() {
                None => path.to_owned(),
                Some(query) => format!("{path}?{query}"),
            };
            parts.path_and_query = Some(target.parse().expect("suffix of valid path and query"));
            *request.uri_mut() = Uri::from_parts(parts).expect("unchanged scheme and authority");
        }
    }
    let is_https = if policy.trust_proxy {
        request
            .headers()
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|p| p == "https")
    } else {
        request.uri().scheme_str() == Some("https")
    };
    let mut response = next.run(request).await;
    let (frame, ancestors) = if let Some(prefix) = prefix {
        prefix_location(&mut response, &prefix);
        ("SAMEORIGIN", "'self'")
    } else {
        ("DENY", "'none'")
    };
    let nonce = match response
        .extensions_mut()
        .remove::<cashpilot_pages_api::layout::ScriptNonce>()
    {
        Some(cashpilot_pages_api::layout::ScriptNonce(nonce)) => nonce,
        None => {
            let mut raw = [0u8; 16];
            let _ = SystemRandom::new().fill(&mut raw);
            URL_SAFE_NO_PAD.encode(raw)
        }
    };
    // 3.x app/captcha.py grants extra origins only to the response
    // rendering that provider's widget, never to the rest of the UI.
    let provider = response
        .extensions_mut()
        .remove::<crate::captcha::Provider>();
    let (scripts, styles, connects, frames) = match provider.map(|p| p.name) {
        Some("turnstile") => {
            let origin = " https://challenges.cloudflare.com";
            (origin, "", "", origin)
        }
        Some("hcaptcha") => {
            let origins = " https://hcaptcha.com https://*.hcaptcha.com";
            (origins, origins, origins, origins)
        }
        Some("recaptcha") => (
            " https://www.google.com/recaptcha/ https://www.gstatic.com/recaptcha/",
            "",
            " https://www.google.com/recaptcha/",
            " https://www.google.com/recaptcha/ https://recaptcha.google.com/recaptcha/",
        ),
        _ => ("", "", "", ""),
    };
    let frame_src = if frames.is_empty() {
        String::new()
    } else {
        format!("frame-src 'self'{frames}; ")
    };
    let policy = format!(
        "default-src 'self'; script-src 'self' https://cdn.jsdelivr.net/npm/chart.js@4.4.8/dist/chart.umd.min.js 'nonce-{nonce}'{scripts}; style-src 'self' https://fonts.googleapis.com 'unsafe-inline'{styles}; font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self'{connects}; {frame_src}frame-ancestors {ancestors}; base-uri 'none'; object-src 'none'; form-action 'self'"
    );
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static(frame));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        PERMISSIONS_POLICY,
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        policy.parse().expect("static policy and base64 nonce"),
    );
    if is_https {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=63072000; includeSubDomains"),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::StatusCode, response::IntoResponse};
    use cashpilot_health::{Server, routes};
    use tower::ServiceExt;

    fn app(proxies: &str) -> Router {
        let settings = cashpilot_config::ServerSettings::parse(|key| {
            (key == "CASHPILOT_BASE_PATH_PROXIES").then_some(proxies)
        })
        .unwrap();
        apply(
            routes(|| async { None::<(Server, _)> }),
            settings.base_path_proxies,
            false,
        )
    }

    fn get(path: &str, peer: &str, header: &str, prefix: &str) -> Request {
        axum::http::Request::builder()
            .uri(path)
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
            .header(header, prefix)
            .body(Body::empty())
            .unwrap()
    }

    const PEER: &str = "172.30.32.2:50000";
    const PREFIX: &str = "/api/hassio_ingress/AbC123-_x";

    #[test]
    fn accepts_only_plain_absolute_paths() {
        assert_eq!(clean(" /app/a.b~c/// "), Some("/app/a.b~c"));
        for bad in [
            "",
            "/",
            "relative/path",
            "//evil.example",
            "/a//b",
            "/a/../b",
            "/a/./b",
            "/a\"onload=\"x",
            "/a<b>",
            "/a b",
            "/%2e",
            &format!("/{}", "x".repeat(200)),
        ] {
            assert_eq!(clean(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn accepts_stripped_and_intact_paths_and_keeps_redirect_queries() {
        let app = app("172.30.32.2, 10.1.2.3/8, not-an-ip, ::1");
        for (peer, header, path) in [
            (PEER, "x-ingress-path", "/api/health".to_owned()),
            (
                "10.2.3.4:5",
                "x-forwarded-prefix",
                format!("{PREFIX}/api/health"),
            ),
            (
                "[::1]:50000",
                "x-ingress-path",
                format!("{PREFIX}/api/health"),
            ),
        ] {
            let response = app
                .clone()
                .oneshot(get(&path, peer, header, &format!("{PREFIX}/")))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()["x-frame-options"], "SAMEORIGIN");
            assert!(
                response.headers()["content-security-policy"]
                    .to_str()
                    .unwrap()
                    .contains("frame-ancestors 'self'")
            );
        }
        let redirect = app
            .oneshot(get("/api/health/?a=b", PEER, "x-ingress-path", PREFIX))
            .await
            .unwrap();
        assert_eq!(redirect.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            redirect.headers()["location"].to_str().unwrap(),
            format!("{PREFIX}/api/health?a=b")
        );
    }

    #[tokio::test]
    async fn netmask_proxies_are_trusted() {
        let response = app("10.0.0.0/255.0.0.0")
            .oneshot(get(
                &format!("{PREFIX}/api/health"),
                "10.2.3.4:5",
                "x-ingress-path",
                PREFIX,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn never_trusts_forwarded_peer_or_falls_through_a_bad_first_header() {
        for (proxies, peer, prefix) in [
            ("", PEER, PREFIX),
            ("172.30.32.2", "172.30.33.9:5", PREFIX),
            ("172.30.32.2", PEER, "/bad/.."),
        ] {
            let mut request = get(
                &format!("{PREFIX}/api/health"),
                peer,
                "x-ingress-path",
                prefix,
            );
            request
                .headers_mut()
                .insert("x-forwarded-prefix", HeaderValue::from_static(PREFIX));
            request
                .headers_mut()
                .insert("x-forwarded-for", HeaderValue::from_static("172.30.32.2"));
            let response = app(proxies).oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response.headers()["x-frame-options"], "DENY");
        }
    }

    #[tokio::test]
    async fn rejects_collisions_with_dashboard_routes_parameters_and_mounts() {
        let app = app("172.30.32.2");
        for prefix in [
            "/api",
            "/api/workers",
            "/fleet",
            "/static",
            "/settings",
            "/api/services/honeygain",
            "/static/js",
            "/i18n/x",
            "/api/health",
        ] {
            let response = app
                .clone()
                .oneshot(get("/api/health", PEER, "x-ingress-path", prefix))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()["x-frame-options"], "DENY", "{prefix}");
        }
        assert!(server_paths(true).iter().any(|p| p == "/metrics"));
        assert!(!server_paths(false).iter().any(|p| p == "/metrics"));
    }

    #[test]
    fn does_not_duplicate_prefix_in_redirects() {
        let mut response = StatusCode::SEE_OTHER.into_response();
        response.headers_mut().insert(
            header::LOCATION,
            HeaderValue::from_static("/cashpilot/login"),
        );
        prefix_location(&mut response, "/cashpilot");
        assert_eq!(response.headers()[header::LOCATION], "/cashpilot/login");
    }
}
