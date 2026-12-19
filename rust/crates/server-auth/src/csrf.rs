//! Same-origin CSRF check matching `app/main.py:4209-4260`.
use axum::http::{HeaderMap, Method, header};
use url::Url;

use crate::session::SessionManager;

pub fn is_unsafe_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

fn authority(scheme: &str, raw: &str) -> Option<(String, u16)> {
    let scheme = scheme.trim().to_ascii_lowercase();
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('/') || raw.contains('@') {
        return None;
    }
    let parsed = Url::parse(&format!("{scheme}://{raw}")).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = match parsed.port() {
        Some(port) => port,
        None => match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => return None,
        },
    };
    Some((host, port))
}

/// Port of `app/main.py::_is_same_origin`.
pub fn is_same_origin(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        return matches!(site, "same-origin" | "none");
    }
    let Some(origin_raw) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let Ok(parsed) = Url::parse(origin_raw) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(origin_host) = parsed.host_str() else {
        return false;
    };
    let Some(origin_port) = parsed.port().or_else(|| match parsed.scheme() {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }) else {
        return false;
    };
    let origin_authority = (origin_host.to_ascii_lowercase(), origin_port);

    let request_scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next_back())
        .map(str::trim)
        .filter(|v| matches!(*v, "http" | "https"))
        .unwrap_or(parsed.scheme());

    let mut allowed = Vec::new();
    if let Some(host_hdr) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
        && let Some(value) = authority(request_scheme, host_hdr)
    {
        allowed.push(value);
    }
    if let Some(xfh) = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
    {
        for entry in xfh.split(',') {
            if let Some(value) = authority(request_scheme, entry) {
                allowed.push(value);
            }
        }
    }
    parsed.scheme().eq_ignore_ascii_case(request_scheme)
        && allowed.iter().any(|h| h == &origin_authority)
}

/// Returns `true` when the request must be refused as a cross-site cookie write.
pub fn should_refuse_csrf(method: &Method, headers: &HeaderMap, base_path: &str) -> bool {
    is_unsafe_method(method)
        && SessionManager::has_session_cookie(headers, base_path)
        && !is_same_origin(headers)
}
