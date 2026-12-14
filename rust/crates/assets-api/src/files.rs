use crate::{IMMUTABLE, fixture, immutable, not_found, representation, tag};
use axum::{
    extract::{Path, Request, rejection::PathRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use httpdate::parse_http_date;
use serde_json::Value;
use std::ops::Range;

fn media_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpeg" | "jpg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn content(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::String(text) => Some(text.as_bytes().to_vec()),
        Value::Array(bytes) => bytes
            .iter()
            .map(|b| u8::try_from(b.as_u64()?).ok())
            .collect(),
        _ => None,
    }
}

fn unchanged(headers: &HeaderMap, etag: &str, modified: &str) -> bool {
    if let Some(tags) = headers.get(header::IF_NONE_MATCH) {
        return tags.to_str().is_ok_and(|list| {
            list.split(',')
                .any(|t| t.trim().trim_start_matches("W/") == etag)
        });
    }
    let Some(since) = headers
        .get(header::IF_MODIFIED_SINCE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_http_date(v).ok())
    else {
        return false;
    };
    parse_http_date(modified).is_ok_and(|time| time <= since)
}

// Single byte ranges, including open ends and suffixes.
fn byte_range(raw: &str, len: usize) -> Result<Range<usize>, StatusCode> {
    let bad = StatusCode::BAD_REQUEST;
    let (unit, spec) = raw.split_once('=').ok_or(bad)?;
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return Err(bad);
    }
    let (first, last) = spec.trim().split_once('-').ok_or(bad)?;
    let (start, end) = if first.is_empty() {
        (len.saturating_sub(last.parse().map_err(|_| bad)?), len)
    } else {
        let end = if last.is_empty() {
            len
        } else {
            last.parse::<usize>()
                .map_err(|_| bad)?
                .saturating_add(1)
                .min(len)
        };
        (first.parse().map_err(|_| bad)?, end)
    };
    if start >= len {
        Err(StatusCode::RANGE_NOT_SATISFIABLE)
    } else if start >= end {
        Err(bad)
    } else {
        Ok(start..end)
    }
}

pub(super) async fn serve(path: Result<Path<String>, PathRejection>, request: Request) -> Response {
    let Ok(Path(path)) = path else {
        return not_found().await;
    };
    if let Some(response) = file(&request, &path) {
        return response;
    }
    not_found().await
}

fn file(request: &Request, path: &str) -> Option<Response> {
    // Only relative keys in the host's immutable snapshot can name an asset.
    if path.contains(['\\', '\0']) || path.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return None;
    }
    let entry = fixture(request).get("assets")?.as_object()?.get(path)?;
    let bytes = content(entry.get("body").unwrap_or(entry))?;
    let media = entry["content_type"]
        .as_str()
        .unwrap_or_else(|| media_type(path));
    let modified = entry["last_modified"]
        .as_str()
        .unwrap_or("Thu, 01 Jan 1970 00:00:00 GMT");
    let etag = entry["etag"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| tag(&bytes));
    let etag_value = HeaderValue::from_str(&etag).ok()?;
    let headers = request.headers();
    if unchanged(headers, &etag, modified) {
        // StaticFiles filters entity headers on 304. The version wrapper
        // only applies Cache-Control to an actual 200 FileResponse.
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        response.headers_mut().insert(header::ETAG, etag_value);
        return Some(response);
    }
    let range = headers
        .get(header::RANGE)
        .filter(|_| {
            headers
                .get(header::IF_RANGE)
                .is_none_or(|v| v == etag_value || v == modified)
        })
        .and_then(|v| v.to_str().ok());
    let media = HeaderValue::from_str(media).ok()?;
    let mut response = if let Some(raw) = range {
        let len = bytes.len();
        let range = match byte_range(raw, len) {
            Ok(range) => range,
            Err(StatusCode::RANGE_NOT_SATISFIABLE) => {
                return Some(
                    (
                        StatusCode::RANGE_NOT_SATISFIABLE,
                        [(header::CONTENT_RANGE, format!("bytes */{len}"))],
                        "",
                    )
                        .into_response(),
                );
            }
            Err(status) => {
                return Some((status, "Range header: range must be requested").into_response());
            }
        };
        let span = format!("bytes {}-{}/{len}", range.start, range.end - 1);
        let slice = bytes[range].to_vec();
        let slice_len = slice.len();
        let mut response = (StatusCode::PARTIAL_CONTENT, slice).into_response();
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, media);
        headers.insert(header::CONTENT_LENGTH, slice_len.into());
        headers.insert(header::CONTENT_RANGE, span.parse().ok()?);
        response
    } else {
        let mut response = representation(request, bytes, media, true);
        if immutable(request) {
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(IMMUTABLE));
        }
        response
    };
    let headers = response.headers_mut();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::LAST_MODIFIED, modified.parse().ok()?);
    headers.insert(header::ETAG, etag_value);
    Some(response)
}
