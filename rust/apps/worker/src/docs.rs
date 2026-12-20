//! Public OpenAPI / Swagger / ReDoc documentation routes matching FastAPI's generated
//! routes (`/openapi.json`, `/docs`, `/redoc`, `/docs/oauth2-redirect`, GET + HEAD).

use std::sync::Arc;

use axum::{Router, body::Body, extract::State, http::Request, response::Response, routing::get};
use serde_json::json;
use tower::ServiceExt;

use crate::state::WorkerState;

pub fn routes() -> Router<Arc<WorkerState>> {
    Router::new()
        .route("/openapi.json", get(serve_doc))
        .route("/docs", get(serve_doc))
        .route("/redoc", get(serve_doc))
        .route("/docs/oauth2-redirect", get(serve_doc))
}

async fn serve_doc(State(state): State<Arc<WorkerState>>, req: Request<Body>) -> Response {
    let mut forward = Request::builder()
        .method(req.method().clone())
        .uri(req.uri().clone())
        .body(Body::empty())
        .unwrap();
    forward
        .extensions_mut()
        .insert(cashpilot_worker_api::Fixture(json!({
            "docs": {
                "version": state.version
            }
        })));
    cashpilot_worker_api::routes()
        .oneshot(forward)
        .await
        .expect("infallible worker-api docs route")
}
