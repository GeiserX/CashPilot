//! GET-only CashPilot legacy and v22 earnings views for disposable synthetic data.
//! This router has no authentication. Do not mount it on a production server.

mod snapshot;
pub use snapshot::{Context, Service, Snapshot, SnapshotError};

use axum::{
    Json, Router,
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Clone, Copy)]
enum Endpoint {
    Summary,
    Daily,
    Breakdown,
    History,
}

enum View {
    Summary,
    Daily(i64),
    Breakdown,
    History(Option<i64>),
}

type Rejection = (StatusCode, Json<Value>);

fn bad_request(detail: &str) -> Rejection {
    (StatusCode::BAD_REQUEST, Json(json!({"detail": detail})))
}

// FastAPI validates the decoded scalar before entering api_earnings_daily.
// A valid but out-of-range integer reaches the handler's separate 400 check.
fn days(input: &str) -> Result<i64, Rejection> {
    let value = input.trim();
    let unsigned = value.strip_prefix(['+', '-']).unwrap_or(value);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    let digits = whole.replace('_', "");
    let valid = whole
        .split('_')
        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        && !fraction.is_empty()
        && fraction.bytes().all(|b| b == b'0');
    if !valid || digits.len() > 4300 {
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
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": [{
                "type": kind, "loc": ["query", "days"], "msg": message, "input": input
            }]})),
        ));
    }
    if !value.starts_with('-')
        && let Ok(count @ 1..=365) = digits.parse::<i64>()
    {
        return Ok(count);
    }
    Err(bad_request("days must be between 1 and 365"))
}

impl Endpoint {
    fn query(self, uri: &Uri) -> Result<View, Rejection> {
        let param = |key: &str| {
            form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .filter(|(name, _)| name == key)
                .map(|(_, value)| value)
                .last()
        };
        Ok(match self {
            Self::Summary => View::Summary,
            Self::Breakdown => View::Breakdown,
            Self::Daily => View::Daily(days(param("days").as_deref().unwrap_or("7"))?),
            Self::History => View::History(match param("period").as_deref().unwrap_or("week") {
                "week" => Some(7),
                "month" => Some(30),
                "year" => Some(365),
                "all" => None,
                _ => return Err(bad_request("period must be week, month, year, or all")),
            }),
        })
    }
}

/// Read one prepared synthetic snapshot and one UTC Unix timestamp per valid GET.
/// Both callbacks must be nonblocking. Return None for an unavailable provider.
pub fn demo_router(
    provider: impl Fn() -> Option<Arc<Snapshot>> + Send + Sync + 'static,
    clock: impl Fn() -> i64 + Send + Sync + 'static,
) -> Router {
    demo_router_with_headers(move |_headers| provider(), clock)
}

/// Same as [`demo_router`], passing request headers to `provider` (for locale selection).
pub fn demo_router_with_headers(
    provider: impl Fn(&axum::http::HeaderMap) -> Option<Arc<Snapshot>> + Send + Sync + 'static,
    clock: impl Fn() -> i64 + Send + Sync + 'static,
) -> Router {
    let source = Arc::new((provider, clock));
    let mut router = Router::new();
    for (path, endpoint) in [
        ("/api/earnings/summary", Endpoint::Summary),
        ("/api/earnings/daily", Endpoint::Daily),
        ("/api/earnings/breakdown", Endpoint::Breakdown),
        ("/api/earnings/history", Endpoint::History),
    ] {
        let source = source.clone();
        router = router
            .route(
                path,
                any(
                    move |method: Method, uri: Uri, headers: axum::http::HeaderMap| {
                        let source = source.clone();
                        async move {
                            // axum::routing::get would also accept HEAD.
                            if method != Method::GET {
                                return (
                                    StatusCode::METHOD_NOT_ALLOWED,
                                    [(header::ALLOW, "GET")],
                                    Json(json!({"detail":"Method Not Allowed"})),
                                )
                                    .into_response();
                            }
                            let view = match endpoint.query(&uri) {
                                Ok(view) => view,
                                Err(error) => return error.into_response(),
                            };
                            let (observe, now) = &*source;
                            observe(&headers)
                                .and_then(|data| data.render(view, now().div_euclid(86_400)))
                                .unwrap_or_else(unavailable)
                        }
                    },
                ),
            )
            .route(
                &format!("{path}/"),
                any(move |uri: Uri| async move {
                    let target = match uri.query() {
                        Some(query) => format!("{path}?{query}"),
                        None => path.to_owned(),
                    };
                    Redirect::temporary(&target)
                }),
            );
    }
    router
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"status":"unavailable"})),
    )
        .into_response()
}
