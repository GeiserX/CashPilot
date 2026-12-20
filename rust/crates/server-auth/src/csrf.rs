//! Same-origin CSRF check matching `app/main.py:4209-4260`.
use axum::http::{HeaderMap, Method, header};

use crate::session::SessionManager;

pub fn is_unsafe_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

/// `app/main.py::_without_default_port`: lowercase, then drop a trailing `:80` or `:443`
/// whatever the scheme.
fn without_default_port(netloc: &str) -> String {
    let netloc = netloc.trim().to_ascii_lowercase();
    for port in [":80", ":443"] {
        if let Some(stripped) = netloc.strip_suffix(port) {
            return stripped.to_owned();
        }
    }
    netloc
}

/// The `netloc` Python's `urllib.parse.urlsplit` returns for an Origin value.
fn origin_netloc(origin: &str) -> &str {
    let Some((scheme, rest)) = origin.split_once(':') else {
        return "";
    };
    let valid_scheme = scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    match rest.strip_prefix("//") {
        Some(after) if valid_scheme => {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            &after[..end]
        }
        _ => "",
    }
}

/// Port of `app/main.py::_is_same_origin` (`app/main.py:4209-4231`): the Origin netloc,
/// without a default port, must equal the Host or an X-Forwarded-Host entry. The scheme is
/// not compared, except for one rule stricter than 3.x: when X-Forwarded-Proto is present,
/// the Origin scheme must match it.
pub fn is_same_origin(headers: &HeaderMap) -> bool {
    // 3.x decodes headers as latin-1, so a header that is not visible ASCII is still
    // present and matches nothing: refuse it rather than treat it as absent.
    if let Some(site) = headers.get("sec-fetch-site") {
        return matches!(site.to_str(), Ok("same-origin" | "none"));
    }
    let Some(origin_value) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin_raw) = origin_value.to_str() else {
        return false;
    };
    let netloc = without_default_port(origin_netloc(origin_raw));
    if netloc.is_empty() {
        return false;
    }

    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next_back())
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| matches!(v.as_str(), "http" | "https"))
    {
        let origin_scheme = origin_raw
            .split_once(':')
            .map(|(s, _)| s)
            .unwrap_or_default();
        if !origin_scheme.eq_ignore_ascii_case(&proto) {
            return false;
        }
    }

    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if without_default_port(host) == netloc {
        return true;
    }
    // Starlette's `headers.get` reads the first X-Forwarded-Host header only.
    headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|entry| without_default_port(entry) == netloc)
        })
}

/// Returns `true` when the request must be refused as a cross-site cookie write.
pub fn should_refuse_csrf(method: &Method, headers: &HeaderMap, base_path: &str) -> bool {
    is_unsafe_method(method)
        && SessionManager::has_session_cookie(headers, base_path)
        && !is_same_origin(headers)
}
