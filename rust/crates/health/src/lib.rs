//! Read-only health snapshots for the two GET /api/health contracts at c3c833f4.
//! A provider supplies a complete observation per request, or None if unavailable.

mod disposable;
mod worker;

use std::{future::Future, num::NonZeroU32, time::Duration};

use axum::{
    Json, Router,
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use cashpilot_contracts::VersionInfo;
use serde::Deserialize;
use serde_json::{Value, json};

pub use disposable::run_disposable;
pub use worker::{Docker, Heartbeat, HeartbeatError, Worker};

pub trait Health {
    fn report(&self, elapsed: Duration) -> (StatusCode, Json<Value>);
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub scheduler_running: bool,
    pub collection_interval_minutes: NonZeroU32,
    pub collection_age_ms: u64,
    pub database_readable: bool,
}

impl Health for Server {
    fn report(&self, elapsed: Duration) -> (StatusCode, Json<Value>) {
        let mut problems = Vec::new();
        if !self.scheduler_running {
            problems.push("scheduler stopped".to_owned());
        }
        // A completed collection, even a failed one, resets this clock. A skipped run does not.
        let age = Duration::from_millis(self.collection_age_ms).saturating_add(elapsed);
        let window = Duration::from_secs(u64::from(self.collection_interval_minutes.get()) * 150);
        if age > window {
            problems.push(format!(
                "no collection completed in {} minutes",
                age.as_secs() / 60
            ));
        }
        if !self.database_readable {
            problems.push("database unreadable".to_owned());
        }
        if problems.is_empty() {
            (StatusCode::OK, Json(json!({"status":"ok"})))
        } else {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"status":"degraded","problems":problems})),
            )
        }
    }
}

/// Supply fresh observations with Duration::ZERO or a cached snapshot and its monotonic age.
/// An absent provider is a separate failure from an observed outage.
pub fn routes<T, F, Fut>(observe: F) -> Router
where
    T: Health + Send + 'static,
    F: Fn() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Option<(T, Duration)>> + Send + 'static,
{
    Router::new()
        .route(
            "/api/health",
            any(move |method: Method| {
                let observe = observe.clone();
                async move {
                    // axum's get() would also accept HEAD. FastAPI registers only GET.
                    if method != Method::GET {
                        return (
                            StatusCode::METHOD_NOT_ALLOWED,
                            [(header::ALLOW, "GET")],
                            Json(json!({"detail":"Method Not Allowed"})),
                        )
                            .into_response();
                    }
                    match observe().await {
                        Some((snapshot, age)) => snapshot.report(age).into_response(),
                        None => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"status":"unavailable"})),
                        )
                            .into_response(),
                    }
                }
            }),
        )
        .fallback(missing)
}

async fn missing(uri: Uri) -> Response {
    if uri.path().trim_end_matches('/') == "/api/health" {
        let mut target = String::from("/api/health");
        if let Some(query) = uri.query() {
            target.push('?');
            target.push_str(query);
        }
        return Redirect::temporary(&target).into_response();
    }
    (StatusCode::NOT_FOUND, Json(json!({"detail":"Not Found"}))).into_response()
}

/// Serve `GET /api/version` with `{product, version, protocol, features}`.
pub fn version_routes(info: VersionInfo) -> Router {
    Router::new().route(
        "/api/version",
        any(move |method: Method| {
            let info = info.clone();
            async move {
                if method != Method::GET {
                    return (
                        StatusCode::METHOD_NOT_ALLOWED,
                        [(header::ALLOW, "GET")],
                        Json(json!({"detail":"Method Not Allowed"})),
                    )
                        .into_response();
                }
                (StatusCode::OK, Json(info)).into_response()
            }
        }),
    )
}
