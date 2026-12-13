use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_deployment_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn deploy(body: Value) -> (u16, Value) {
    let req = Request::post("/api/deploy/absent")
        .extension(Caller {
            uid: 17,
            role: "owner".to_owned(),
        })
        .extension(Fixture(json!({})))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = routes().oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let data = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap())
}

// Pydantic's lax `int | None` takes 1.0 as 1 and refuses 1.5 with int_from_float.
#[tokio::test]
async fn integral_floats_pass_instances_and_route_validation() {
    let (status, body) = deploy(json!({"instances": 1.0, "route": 0.0})).await;
    assert_ne!(status, 422, "{body}");
}

#[tokio::test]
async fn fractional_floats_fail_instances_and_route_validation() {
    let msg = "Input should be a valid integer, got a number with a fractional part";
    let (status, body) = deploy(json!({"instances": 1.5, "route": 2.5})).await;
    assert_eq!(status, 422);
    assert_eq!(
        body,
        json!({"detail":[
            {"type":"int_from_float","loc":["body","instances"],"msg":msg},
            {"type":"int_from_float","loc":["body","route"],"msg":msg},
        ]})
    );
}

async fn idlepay(key: &str) -> (u16, Value) {
    let f = json!({"workers":[{"id":7,"name":"Lab","client_id":"node-a","status":"online","url":"invented",
        "system_info":{"arch":"amd64","docker_available":true}}]});
    let req = Request::post("/api/deploy/idlepay?worker_id=7")
        .extension(Caller {
            uid: 17,
            role: "owner".to_owned(),
        })
        .extension(Fixture(f))
        .header("content-type", "application/json")
        .body(Body::from(json!({"env":{"IDLEPAY_KEY":key}}).to_string()))
        .unwrap();
    let response = routes().oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let data = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&data).unwrap())
}

// The oracle checks every catalog pattern on the merged env, secrets included,
// and names only the field (app/main.py:5748-5759 at c3c833f).
#[tokio::test]
async fn posted_secret_is_held_to_its_pattern_and_never_echoed() {
    let (status, body) = idlepay("not-a-key").await;
    assert_eq!(status, 400, "{body}");
    let text = body.to_string();
    assert!(text.contains("Enrollment key"), "{text}");
    assert!(!text.contains("not-a-key"), "{text}");
    let (status, body) = idlepay("ipk_good-key").await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.to_string().contains("ipk_good-key"), "{body}");
}
