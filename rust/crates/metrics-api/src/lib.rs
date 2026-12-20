//! Synthetic, in-process GET /metrics. No ambient clock or collector access.
#![forbid(unsafe_code)]

mod families;
pub mod live;
mod observations;
mod text;

use axum::{
    Json, Router,
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::any,
};
use serde_json::{Value, json};
use text::{Kind, Registry};

#[derive(Clone, Debug)]
pub struct Caller {
    pub uid: i64,
    pub role: String,
}

#[derive(Clone)]
pub struct Fixture(pub Value);

pub const CONTENT_TYPE: &str = "text/plain; version=1.0.0; charset=utf-8";

pub fn routes() -> Router {
    Router::new()
        .route("/metrics", any(scrape))
        .route("/metrics/", any(scrape))
}

/// Match the startup flag without reading the environment.
pub fn enabled(flag: &Value) -> bool {
    match flag {
        Value::Bool(b) => *b,
        Value::String(s) => matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        _ => false,
    }
}

/// Render an already authorized, synthetic snapshot, also usable by Desktop.
pub fn exposition(snapshot: &Value) -> String {
    let mut registry = Registry::default();
    observations::populate(&mut registry, snapshot);
    // A one-shot render is one refresh, so it counts each unparseable heartbeat once.
    for id in observations::unparseable_heartbeats(snapshot) {
        registry
            .series("worker_heartbeat_unparseable_total", &[&id])
            .value += 1.0;
    }
    registry.render(snapshot["created_at"].as_f64().unwrap_or_default())
}

async fn scrape(request: Request) -> Response {
    let absent = Value::Null;
    let data = request
        .extensions()
        .get::<Fixture>()
        .map_or(&absent, |f| &f.0);
    if !enabled(&data["enabled"]) {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": "Not Found"}))).into_response();
    }
    if request.uri().path().ends_with('/') {
        let mut target = String::from("/metrics");
        if let Some(query) = request.uri().query() {
            target.push('?');
            target.push_str(query);
        }
        return Redirect::temporary(&target).into_response();
    }
    if request.method() != Method::GET {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET")],
            Json(json!({"detail":"Method Not Allowed"})),
        )
            .into_response();
    }
    // The host supplies the access decision. The handler never inspects headers.
    if request.extensions().get::<Caller>().is_none()
        || data
            .get("authorized")
            .is_some_and(|v| v.as_bool() != Some(true))
    {
        return (
            StatusCode::UNAUTHORIZED,
            axum::body::Body::from("Unauthorized"),
        )
            .into_response();
    }
    ([(header::CONTENT_TYPE, CONTENT_TYPE)], exposition(data)).into_response()
}
