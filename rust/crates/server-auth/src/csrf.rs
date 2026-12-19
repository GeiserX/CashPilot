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

fn without_default_port(netloc: &str) -> &str {
    let trimmed = netloc.trim();
    trimmed
        .strip_suffix(":80")
        .or_else(|| trimmed.strip_suffix(":443"))
        .unwrap_or(trimmed)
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
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let origin_netloc = match parsed.port() {
        Some(port) => format!("{}:{}", host.to_ascii_lowercase(), port),
        None => host.to_ascii_lowercase(),
    };
    let origin_norm = without_default_port(&origin_netloc);
    if origin_norm.is_empty() {
        return false;
    }

    let mut allowed: Vec<String> = Vec::new();
    if let Some(host_hdr) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        allowed.push(without_default_port(&host_hdr.to_ascii_lowercase()).to_owned());
    }
    if let Some(xfh) = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
    {
        for entry in xfh.split(',') {
            let norm = without_default_port(&entry.trim().to_ascii_lowercase()).to_owned();
            if !norm.is_empty() {
                allowed.push(norm);
            }
        }
    }
    allowed.iter().any(|h| h == origin_norm)
}

/// Returns `true` when the request must be refused as a cross-site cookie write.
pub fn should_refuse_csrf(method: &Method, headers: &HeaderMap, base_path: &str) -> bool {
    is_unsafe_method(method)
        && SessionManager::has_session_cookie(headers, base_path)
        && !is_same_origin(headers)
}
