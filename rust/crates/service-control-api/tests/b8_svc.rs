use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_service_control_api::{Caller, Fixture, Replay};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(
    router: &Router,
    input: &Value,
    role: &str,
    method: &str,
    path: &str,
    status: u16,
) -> Value {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .extension(Fixture(input.clone()))
        .extension(Caller {
            uid: 5,
            role: role.into(),
        })
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(req).await.unwrap();
    let actual = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(actual, status, "{method} {path} {bytes:?}");
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn direct_removal_retry_preserves_proxy_cleanup_observations() {
    let replay = Replay::default();
    let r = replay.routes();
    let mut f = json!({
        "now": 4000,
        "workers": [{
            "id": 2,
            "name": "alpha",
            "url": "synthetic",
            "status": "online",
            "key_confirmed": true,
            "last_heartbeat": 3950,
            "system_info": {
                "docker_available": true,
                "containers_listed": true,
                "proxied": [],
                "proxied_listed": true,
                "routes_read": true
            },
            "containers": [{"slug": "demo"}],
            "lifecycle": {"demo": {"proxy_error": "proxy cleanup failed"}}
        }],
        "deployments": [{"slug": "demo", "deployed_at": 100}],
        "placements": [{"slug": "demo", "worker_id": 2, "deployed_at": 100}],
        "proxied_copies": [{"worker_id": 2, "slug": "demo", "proxy_id": 8}]
    });

    let first = call(&r, &f, "writer", "DELETE", "/api/remove/demo", 200).await;
    assert_eq!(first["status"], "removed");
    assert_eq!(first["proxied_error"], "proxy cleanup failed");
    assert_eq!(
        call(&r, &f, "viewer", "GET", "/api/status", 200).await,
        json!([])
    );
    assert_eq!(replay.records().await.unwrap().copies.len(), 1);

    // Retry with the same heartbeat and a lifecycle observation confirming proxy cleanup.
    f["workers"][0]["lifecycle"] = json!({"demo": {"proxied": ["cashpilot-demo-p8"]}});
    let retry = call(&r, &f, "writer", "DELETE", "/api/remove/demo", 200).await;
    assert_eq!(retry["status"], "removed");
    assert_eq!(retry["proxied"], json!(["cashpilot-demo-p8"]));
    assert!(retry.get("container").is_none());
    assert!(replay.records().await.unwrap().copies.is_empty());
    assert_eq!(
        call(&r, &f, "viewer", "GET", "/api/status", 200).await,
        json!([])
    );
}
