use crate::{IMMUTABLE, fixture, immutable, not_found, representation, tag};
use axum::{
    extract::{Path, Request, rejection::PathRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use httpdate::parse_http_date;
use serde_json::Value;
use std::{
    ops::Range,
    time::{Duration, UNIX_EPOCH},
};

// Starlette FileResponse uses the shortest decimal Python float (including
// ".0" for whole seconds) and the uncompressed byte count. MD5 here is an
// HTTP cache validator, never an integrity check.
fn validators(mtime: Duration, len: usize) -> (String, String) {
    let mut decimal = ryu::Buffer::new();
    let seconds = decimal.format_finite(mtime.as_secs_f64());
    let hash = md5::compute(format!("{seconds}-{len}"));
    (
        httpdate::fmt_http_date(UNIX_EPOCH + mtime),
        format!(r#""{hash:x}""#),
    )
}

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

fn if_match_satisfied(headers: &HeaderMap, etag: &str) -> bool {
    let mut saw_header = false;
    for value in headers.get_all(header::IF_MATCH) {
        saw_header = true;
        let Ok(list) = value.to_str() else {
            continue;
        };
        if list.trim() == "*" {
            return true;
        }
        if !etag.starts_with("W/")
            && list
                .split(',')
                .map(str::trim)
                .any(|t| !t.starts_with("W/") && t == etag)
        {
            return true;
        }
    }
    !saw_header
}

fn unchanged(headers: &HeaderMap, etag: &str, modified: Option<&str>) -> bool {
    let mut saw_inm = false;
    for tags in headers.get_all(header::IF_NONE_MATCH) {
        saw_inm = true;
        if tags.to_str().is_ok_and(|list| {
            list.trim() == "*"
                || list
                    .split(',')
                    .any(|t| t.trim().trim_start_matches("W/") == etag)
        }) {
            return true;
        }
    }
    if saw_inm {
        return false;
    }
    let Some(modified) = modified else {
        return false;
    };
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
    if let Some(response) = file(&request, &path, false) {
        return response;
    }
    not_found().await
}

pub(super) async fn serve_bundled(
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> Response {
    let Ok(Path(path)) = path else {
        return not_found().await;
    };
    if let Some(response) = file(&request, &path, true) {
        return response;
    }
    not_found().await
}

fn file(request: &Request, path: &str, allow_bundled: bool) -> Option<Response> {
    // Only relative keys in the host's immutable snapshot can name an asset.
    if path.contains(['\\', '\0']) || path.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return None;
    }
    let (bytes, media, modified, etag) = match fixture(request).get("assets") {
        Some(assets) => {
            let entry = assets.as_object()?.get(path)?;
            let bytes = content(entry.get("body").unwrap_or(entry))?;
            let media = entry["content_type"]
                .as_str()
                .unwrap_or_else(|| media_type(path))
                .to_owned();
            let modified = Some(
                entry["last_modified"]
                    .as_str()
                    .unwrap_or("Thu, 01 Jan 1970 00:00:00 GMT")
                    .to_owned(),
            );
            let etag = entry["etag"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| tag(&bytes));
            (bytes, media, modified, etag)
        }
        None if allow_bundled => {
            let bytes = cashpilot_bundled_assets::static_file(path)?.to_vec();
            let media = media_type(path).to_owned();
            let (date, etag) =
                validators(cashpilot_bundled_assets::static_mtime(path)?, bytes.len());
            (bytes, media, Some(date), etag)
        }
        None => return None,
    };
    let etag_value = HeaderValue::from_str(&etag).ok()?;
    let headers = request.headers();
    if !if_match_satisfied(headers, &etag) {
        return Some(StatusCode::PRECONDITION_FAILED.into_response());
    }
    if unchanged(headers, &etag, modified.as_deref()) {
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
                .is_none_or(|v| v == etag_value || modified.as_deref().is_some_and(|m| v == m))
        })
        .and_then(|v| v.to_str().ok());
    let media = HeaderValue::from_str(&media).ok()?;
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
    if let Some(modified) = modified {
        headers.insert(header::LAST_MODIFIED, modified.parse().ok()?);
    }
    headers.insert(header::ETAG, etag_value);
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starlette_validators_match_frozen_favicon() {
        let reference: Value =
            serde_json::from_str(include_str!("../../../compat/pages-http/s5.json")).unwrap();
        let case = &reference["assets"][0];
        let (modified, etag) = validators(
            Duration::new(1_797_616_038, 129_002_000),
            case[3].as_u64().unwrap() as usize,
        );
        assert_eq!(case[4]["last-modified"], modified);
        assert_eq!(case[4]["etag"], etag);
    }
}
