use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_star_prompt_api::{arm, routes};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

#[tokio::test]
async fn star_prompt_lifecycle_persists_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let app = routes(store.clone());

    // Initially false.
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/star-prompt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body, json!({"show": false}));

    // Arm once.
    assert!(arm(&store));
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/star-prompt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body, json!({"show": true}));

    // Invalid action returns 400.
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/star-prompt")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"action":"later"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Dismiss persists and arm() stays false afterwards.
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/star-prompt")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"action":"dismissed"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body, json!({"show": false}));

    assert!(!arm(&store));

    // Reopen store and verify dismissed state survived restart.
    drop(app);
    drop(store);
    let (reopened, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let app2 = routes(Arc::new(reopened));
    let resp = app2
        .oneshot(
            Request::get("/api/star-prompt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body, json!({"show": false}));
}
