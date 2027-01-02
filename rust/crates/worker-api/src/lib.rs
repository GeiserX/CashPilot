//! In-process replay of synthetic CashPilot worker requests. Never mount on a server.
#![forbid(unsafe_code)]

mod backup;
mod deployment;
mod docs;
mod inventory;
mod isolation;
pub use isolation::{operator_outside_names, proxy_errors};
pub use lifecycle::int_text;
mod landing;
pub use landing::docker_access_text;
pub mod lenient_json;
mod lifecycle;
pub mod observations;
mod proxied;
mod updates;

pub use updates::refused_option;

use axum::{
    Extension, Json, Router,
    extract::Request,
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;

/// Synthetic worker observations supplied independently for each request.
#[derive(Clone)]
pub struct Fixture(pub serde_json::Value);

/// Trusted harness decision. No request field or fixture value grants access.
#[derive(Clone, Copy)]
pub struct Authorized;

/// Assemble the worker surface for Tower callers with a request-local [`Fixture`].
pub fn routes() -> Router {
    Router::new()
        .merge(inventory::routes())
        .merge(observations::routes())
        .merge(lifecycle::routes())
        .merge(deployment::routes())
        .merge(proxied::routes())
        .merge(backup::routes())
        .merge(isolation::routes())
        .merge(updates::routes())
        .merge(landing::routes())
        .route("/api/health", get(health))
        .route("/api/containers/{slug}/wallet-seed", post(refuse_reveal))
        .route_layer(middleware::from_fn(worker_access))
        // Only FastAPI's generated documentation routes also serve public HEAD.
        .merge(docs::routes())
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(|| async { (StatusCode::NOT_FOUND, Json(json!({"detail": "Not Found"}))) })
}

async fn worker_access(request: Request, next: Next) -> Response {
    // Axum automatically dispatches HEAD to GET. FastAPI's decorators do not.
    if request.method() == Method::HEAD {
        return method_not_allowed().await;
    }
    let health = request.method() == Method::GET && request.uri().path() == "/api/health";
    if health || request.extensions().get::<Authorized>().is_some() {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"detail": "Invalid API key"})),
    )
        .into_response()
}

async fn method_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail": "Method Not Allowed"})),
    )
        .into_response()
}

async fn health(Extension(Fixture(value)): Extension<Fixture>) -> Response {
    use cashpilot_health::{Health, Worker};
    match serde_json::from_value::<Worker>(value["health"].clone()) {
        Ok(observation) => observation
            .report(std::time::Duration::ZERO)
            .into_response(),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"status":"unavailable"})),
        )
            .into_response(),
    }
}

// A replay has no owner approval and cannot read or return wallet contents.
async fn refuse_reveal() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"detail": {
            "error": "step_up_rejected",
            "message": "The password confirmation is missing or malformed. Nothing was read."
        }})),
    )
        .into_response()
}
