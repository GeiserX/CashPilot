//! Public asset routes for the in-process server fixture host.
#![forbid(unsafe_code)]

mod bundles;
mod files;

use axum::{
    Json, Router,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;

pub use bundles::bundle_js;

/// Accepted for host compatibility. These public URLs ignore identity.
#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone, Debug, Default)]
pub struct Fixture(pub Value);

pub fn routes() -> Router {
    common_routes().route("/static/{*path}", get(files::serve))
}

/// Public asset routes backed by the compile-time bundled static files and
/// locale tables when no synthetic `Fixture` overrides them.
pub fn routes_bundled() -> Router {
    common_routes().route("/static/{*path}", get(files::serve_bundled))
}

fn common_routes() -> Router {
    Router::new()
        .route("/static", get(mount_redirect))
        .route("/static/", get(not_found))
        .route("/i18n", get(mount_redirect))
        .route("/i18n/{*path}", get(bundles::serve))
        .route("/i18n/", get(bundles::not_found))
        .route("/docs", get(not_found))
        .route("/openapi.json", get(not_found))
}

async fn mount_redirect(request: Request) -> Response {
    slash_redirect(&request, &format!("{}/", request.uri().path()))
}

fn slash_redirect(request: &Request, path: &str) -> Response {
    let uri = request.uri();
    let base = fixture(request)["base_path"].as_str().unwrap_or_default();
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()));
    let origin = host
        .map(|host| format!("{}://{host}", uri.scheme_str().unwrap_or("http")))
        .unwrap_or_default();
    let query = uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    axum::response::Redirect::temporary(&format!("{origin}{base}{path}{query}")).into_response()
}

async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail":"Not Found"}))).into_response()
}

fn fixture(request: &Request) -> &Value {
    request
        .extensions()
        .get::<Fixture>()
        .map_or(&Value::Null, |f| &f.0)
}

const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// The server checks the major and minor only. Keep the entire displayed
/// release when matching one of the query's possibly repeated v fields.
pub fn versioned(version: &str, query: &str) -> bool {
    let version =
        version.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c));
    let version = version.strip_prefix('v').unwrap_or(version);
    let mut parts = version.split('.');
    for _ in 0..2 {
        let Some(part) = parts.next() else {
            return false;
        };
        if !(1..=9).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    form_urlencoded::parse(query.as_bytes())
        .any(|(key, value)| key == "v" && value.strip_prefix('v') == Some(version))
}

fn immutable(request: &Request) -> bool {
    versioned(
        fixture(request)["version"].as_str().unwrap_or_default(),
        request.uri().query().unwrap_or_default(),
    )
}

fn tag(bytes: &[u8]) -> String {
    let digest = format!("{:x}", Sha256::digest(bytes));
    format!("\"{:.16}\"", digest)
}

fn compression_excluded(media: &HeaderValue) -> bool {
    let Ok(raw) = media.to_str() else {
        return false;
    };
    let kind = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(
        kind.as_str(),
        "application/gzip"
            | "application/x-gzip"
            | "application/zip"
            | "font/woff"
            | "font/woff2"
            | "image/avif"
            | "image/gif"
            | "image/jpeg"
            | "image/png"
            | "image/webp"
            | "text/event-stream"
    ) || matches!(kind.split('/').next(), Some("audio" | "video"))
}

fn representation(request: &Request, bytes: Vec<u8>, media: HeaderValue, file: bool) -> Response {
    // StaticFiles suppresses the body before GZipMiddleware sees a HEAD.
    // The JS handler produces a full Response even for HEAD.
    let eligible = bytes.len() >= 1024
        && !(file && request.method() == axum::http::Method::HEAD)
        && !compression_excluded(&media);
    let gzip = eligible
        && request
            .headers()
            .get(header::ACCEPT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("gzip"));
    let bytes = if gzip {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&bytes).expect("write to memory");
        encoder.finish().expect("finish in memory")
    } else {
        bytes
    };
    let len = bytes.len();
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, media);
    headers.insert(header::CONTENT_LENGTH, len.into());
    if eligible {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if gzip {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    response
}
