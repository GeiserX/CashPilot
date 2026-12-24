use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use cashpilot_reading_health::{Caller, Context, demo_router};
use chrono::{DateTime, Utc};
use serde_json::Value;
use tower::ServiceExt;

pub const SEED: &str = include_str!("seed.sql");
pub const NOW: &str = "2026-10-29T10:20:30Z";
pub const SCORES: &str = "/api/health/scores";
pub const FLATLINES: &str = "/api/earnings/flatlines";

pub fn context() -> Context {
    Context {
        names: [("alpha".into(), "Alpha Service".into())].into(),
        quiet_days: [("slow".into(), 30)].into(),
    }
}

pub fn fixture() -> Router {
    demo_router(
        context(),
        || NOW.parse::<DateTime<Utc>>().unwrap(),
        |db| {
            db.execute_batch(SEED)?;
            // Accounts get a random id, and accounts without a rule are ordered by it.
            db.execute_batch("UPDATE source_accounts SET id = platform || '/' || source")
        },
    )
    .unwrap()
}

pub async fn get(router: &Router, uri: &str, role: Option<Caller>, expected: StatusCode) -> Value {
    let mut request = Request::get(uri).body(Body::empty()).unwrap();
    if let Some(caller) = role {
        request.extensions_mut().insert(caller);
    }
    let response = router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), expected, "{uri} as {role:?}");
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = to_bytes(response.into_body(), 128 * 1024).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}
