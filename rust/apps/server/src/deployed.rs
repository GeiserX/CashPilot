//! Production `POST /api/services/{slug}/drift/ignore`, ported from Python 3.x
//! `app/main.py:4641-4663` (`api_drift_ignore`).
//!
//! `GET /api/services/deployed` stays CARRIED (`501`): its rows read in-process state the
//! Rust server does not keep yet (`_collector_alerts`, `_windowed_hints`, the account-disabled
//! evidence). See `rust/PLAN.md` §7.

use std::collections::HashMap;
use std::sync::OnceLock;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use cashpilot_deployment_api::drift::catalog_fingerprint;
use cashpilot_i18n::Catalog as Messages;
use serde_json::{Value, json};

use crate::live_routes::{LiveState, load_catalog, resolve_locale};

fn message_tables() -> &'static HashMap<&'static str, Value> {
    static TABLES: OnceLock<HashMap<&'static str, Value>> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut out = HashMap::new();
        for &locale in cashpilot_catalog::LOCALES {
            if let Some(raw) = cashpilot_bundled_assets::locale_json(locale)
                && let Ok(val) = serde_json::from_slice::<Value>(raw)
            {
                out.insert(locale, val);
            }
        }
        out
    })
}

pub(crate) fn messages_for(locale: &'static str) -> Messages<'static> {
    let tables = message_tables();
    let en = tables.get("en").unwrap_or(&Value::Null);
    let active = tables.get(locale).unwrap_or(&Value::Null);
    Messages::web(locale, en, active)
}

/// Port of `app/main.py:4645-4663` (`POST /api/services/{slug}/drift/ignore`).
/// Mounted behind `AccessClass::Owner` (`_require_owner`).
pub(crate) async fn post_drift_ignore(
    State(state): State<LiveState>,
    Path(slug): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    // FastAPI validates the query before the handler runs: the last `worker_id` wins
    // (Starlette's `QueryParams`), and a bare `worker_id` reads as "".
    let mut raw_worker_id: Option<String> = None;
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if k == "worker_id" {
            raw_worker_id = Some(v.into_owned());
        }
    }
    // 3.x `_validation_error_handler` drops `input` and `ctx` under `/api/services/`.
    let rejected = |kind: &str, msg: &str| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": [{ "type": kind, "loc": ["query", "worker_id"], "msg": msg }]
            })),
        )
            .into_response()
    };
    let worker_id = match raw_worker_id.as_deref().map(lax_int) {
        None => return rejected("missing", "Field required"),
        Some(Ok(id)) => id,
        Some(Err(LaxIntError::Parsing)) => {
            return rejected(
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            );
        }
        Some(Err(LaxIntError::Size)) => {
            return rejected(
                "int_parsing_size",
                "Unable to parse input string as an integer, exceeded maximum size",
            );
        }
    };

    let cat = load_catalog();
    let Some(svc) = cat.get(&slug) else {
        let locale = resolve_locale(&headers);
        let m = messages_for(locale);
        let detail = m.t("api.service_not_found", &json!({ "slug": slug }));
        return (StatusCode::NOT_FOUND, Json(json!({ "detail": detail }))).into_response();
    };

    let fp = catalog_fingerprint(svc.data());
    // `f"{slug}|{worker_id}"` with Python's unbounded int.
    if state
        .store
        .ignore_drift_key(&format!("{slug}|{worker_id}"), &fp)
        .is_err()
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    (StatusCode::OK, Json(json!({ "status": "ignored" }))).into_response()
}

#[derive(Debug, PartialEq, Eq)]
enum LaxIntError {
    Parsing,
    Size,
}

/// A query string read as `int` the way pydantic-core 2.46 does in lax mode
/// (`src/input/shared.rs` `str_as_int`): first as a JSON integer, then once more after
/// `clean_int_str`. Returns the decimal form Python's `str(int)` prints, of any size.
fn lax_int(raw: &str) -> Result<String, LaxIntError> {
    match json_int(raw) {
        Ok(int) => return Ok(int),
        Err(JsonIntError::OutOfRange) => return Err(LaxIntError::Size),
        Err(JsonIntError::Invalid) => {}
    }
    let cleaned = clean_int_str(raw).ok_or(LaxIntError::Parsing)?;
    json_int(&cleaned).map_err(|_| LaxIntError::Parsing)
}

enum JsonIntError {
    Invalid,
    OutOfRange,
}

/// jiter 0.14 `NumberInt::try_from(&[u8])`: `-?(0|[1-9][0-9]*)` filling the whole input,
/// out of range past 4300 bytes of sign and digits.
fn json_int(s: &str) -> Result<String, JsonIntError> {
    let bytes = s.as_bytes();
    let negative = bytes.first() == Some(&b'-');
    let start = usize::from(negative);
    match bytes.get(start) {
        Some(b'0') if bytes.len() == start + 1 => Ok("0".to_owned()),
        Some(b'1'..=b'9') => {
            let end = start
                + bytes[start..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
            if end > 4300 {
                Err(JsonIntError::OutOfRange)
            } else if end != bytes.len() {
                Err(JsonIntError::Invalid)
            } else {
                Ok(s.to_owned())
            }
        }
        _ => Err(JsonIntError::Invalid),
    }
}

/// pydantic-core 2.46 `clean_int_str`: trim, one sign, leading zeros, `.0+`, single
/// underscores. `None` when nothing changed or the shape is refused.
fn clean_int_str(raw: &str) -> Option<String> {
    let len_before = raw.len();
    let mut s = raw.trim();
    if let Some(suffix) = s.strip_prefix('+') {
        if suffix.starts_with('-') {
            return None;
        }
        s = suffix;
    }
    let mut negative = false;
    if let Some(suffix) = s.strip_prefix('-') {
        if suffix.starts_with('-') || suffix.starts_with('+') {
            return None;
        }
        negative = true;
        s = suffix;
    }
    s = strip_leading_zeros(s)?;
    if let Some(i) = s.find('.') {
        let decimals = &s[i + 1..];
        if !decimals.is_empty() && decimals.bytes().all(|c| c == b'0') {
            s = &s[..i];
        }
    }
    let sign = if negative { "-" } else { "" };
    if !s.starts_with('_') && !s.ends_with('_') && s.contains('_') && !s.contains("__") {
        return Some(format!("{sign}{}", s.replace('_', "")));
    }
    if len_before == s.len() {
        return None;
    }
    Some(format!("{sign}{s}"))
}

/// pydantic-core 2.46 `strip_leading_zeros`.
fn strip_leading_zeros(s: &str) -> Option<&str> {
    let mut chars = s.char_indices();
    match chars.next() {
        Some((_, '0')) => {}
        Some((_, c)) if c.is_ascii_digit() || c == '-' => return Some(s),
        _ => return None,
    }
    for (i, c) in chars {
        match c {
            '0' | '_' => {}
            '1'..='9' | '-' => return Some(&s[i..]),
            // `i - 1` is the byte before the dot: a `0` or `_`, both one byte.
            '.' => return Some(&s[i - 1..]),
            _ => return None,
        }
    }
    Some(&s[s.len() - 1..])
}
