use axum::{body::Body, body::to_bytes, http::Request};
use cashpilot_deployment_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn deploy(body: Value) -> (u16, Value) {
    let f = json!({
        "workers":[{"id":7,"name":"Lab","client_id":"node-a","status":"online","url":"invented",
            "system_info":{"egress_ip":"exit-home","arch":"amd64","docker_available":true,"features":["proxy_tunnel","proxied_if_running"]},
            "observations":{"honeygain":{"container_id":"demo-copy","targets":{"1":"0123456789abcdef"}}}}],
        "deployments":[{"slug":"honeygain","worker_id":7,"spec":{"env":{"HONEYGAIN_DEVICE_NAME":"cashpilot-cashpilot"},"present":["HONEYGAIN_EMAIL","HONEYGAIN_PASSWORD"]}}]
    });
    let req = Request::post("/api/deploy/honeygain")
        .extension(Caller {
            uid: 17,
            role: "owner".to_owned(),
        })
        .extension(Fixture(f))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = routes().oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let data = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap())
}

/// The sender refuses a malformed expected id with 422 before it compares targets
/// (app/main.py:9195-9196 at c3c833f, `_DEPLOY_TARGET_ID`).
#[tokio::test]
async fn malformed_expected_container_is_422_before_target_check() {
    for bad in ["bad", "0123456789ABCDEF", "0123456789a", ""] {
        let (status, body) = deploy(json!({"expected_containers":{"1":bad}})).await;
        assert_eq!(status, 422, "{bad:?} {body}");
        assert!(body["detail"].is_string(), "{body}");
    }
    let (status, body) = deploy(json!({"expected_containers":{"1":"0123456789abcdef"}})).await;
    assert_eq!(status, 200, "{body}");
}
