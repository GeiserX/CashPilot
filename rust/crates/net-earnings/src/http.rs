use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use serde_json::{Value, json};

use crate::Snapshot;

const PATH: &str = "/api/earnings/net";

/// Synthetic role supplied only by a Tower request extension.
#[derive(Clone, Copy, Debug)]
pub enum Caller {
    Reader,
    Fleet,
    Viewer,
    Writer,
    Owner,
}

fn days(uri: &Uri) -> Result<i64, Value> {
    let Some((_, input)) = form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(name, _)| name == "days")
        .last()
    else {
        return Ok(30);
    };
    let value = input.trim();
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    let valid = whole
        .split('_')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        && !fraction.is_empty()
        && fraction.bytes().all(|b| b == b'0');
    if valid && let Ok(n) = whole.replace('_', "").parse::<i64>() {
        return Ok(if value.starts_with('-') { 1 } else { n.max(1) });
    }
    let (kind, message) = if valid {
        (
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size",
        )
    } else {
        (
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
        )
    };
    Err(json!({"detail":[{"type":kind, "loc":["query","days"], "msg":message, "input":input}]}))
}

fn error(code: StatusCode, detail: &str) -> Response {
    (code, Json(json!({"detail": detail}))).into_response()
}

/// The nonblocking provider receives a clamped trailing window once per
/// authorized GET. No middleware, credentials, listener or live data sources.
pub fn demo_router(provider: impl Fn(i64) -> Option<Snapshot> + Send + Sync + 'static) -> Router {
    snapshot_router(move |days| provider(days).ok_or(StatusCode::SERVICE_UNAVAILABLE))
}

/// A failed live read is an internal error. The demo provider may instead
/// intentionally have no snapshot available.
pub fn live_router<E>(
    provider: impl Fn(i64) -> Result<Snapshot, E> + Send + Sync + 'static,
) -> Router {
    snapshot_router(move |days| provider(days).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR))
}

fn snapshot_router(
    provider: impl Fn(i64) -> Result<Snapshot, StatusCode> + Send + Sync + 'static,
) -> Router {
    let provider = Arc::new(provider);
    Router::new()
        .route(
            PATH,
            any(
                move |method: Method, uri: Uri, caller: Option<Extension<Caller>>| {
                    let provider = Arc::clone(&provider);
                    async move {
                        if method != Method::GET {
                            return (
                                StatusCode::METHOD_NOT_ALLOWED,
                                [(header::ALLOW, "GET")],
                                Json(json!({"detail":"Method Not Allowed"})),
                            )
                                .into_response();
                        }
                        let days = match days(&uri) {
                            Ok(days) => days,
                            Err(body) => {
                                return (StatusCode::UNPROCESSABLE_ENTITY, Json(body))
                                    .into_response();
                            }
                        };
                        match caller.map(|Extension(role)| role) {
                            None => return error(StatusCode::UNAUTHORIZED, "Not authenticated"),
                            Some(Caller::Reader) => {
                                return error(StatusCode::FORBIDDEN, "Read-only token");
                            }
                            Some(Caller::Fleet) => {
                                return error(
                                    StatusCode::FORBIDDEN,
                                    "The fleet key only enrolls workers",
                                );
                            }
                            Some(Caller::Viewer | Caller::Writer | Caller::Owner) => {}
                        }
                        match provider(days) {
                            Ok(snapshot) => Json(snapshot.summarise(days)).into_response(),
                            Err(failure) => error(failure, "Net earnings unavailable"),
                        }
                    }
                },
            ),
        )
        .route(
            "/api/earnings/net/",
            any(|uri: Uri| async move {
                let target = uri
                    .query()
                    .map_or_else(|| PATH.to_owned(), |q| format!("{PATH}?{q}"));
                Redirect::temporary(&target)
            }),
        )
}
