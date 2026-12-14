use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use cashpilot_proxy_directory_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(router: &Router, fixture: &Value, method: &str, path: &str) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(format!("/api/proxies{path}"))
        .extension(Caller {
            uid: 1,
            role: "owner".into(),
        })
        .extension(Fixture(fixture.clone()))
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(req).await.unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn fixture() -> Value {
    json!({
        "today":"2001-02-03",
        "proxies":[{"id":4,"definition":{"name":"Four","kind":"http","label":"label_D"},
            "state":{"last_exit":"label_A"}}],
        "workers":[{"id":7,"name":"Box","supported":true,"eligible":true,"line":"label_A",
              "direct":["demo"],"entries":[]}],
        "services":[{"slug":"demo","needs":[],"volumes":[],"records":[]}],
        "outcomes":[{"proxy_id":4,"worker_id":7,"tested":true,"exit":"label_B","country":"XX","ms":17}]
    })
}

// The Python test handler declares no slug parameter, so an extra slug that is
// not a valid label is ignored there; it must not turn the test into a 422.
#[tokio::test]
async fn proxy_test_ignores_an_extra_invalid_slug() {
    let router = routes();
    let (status, body) = call(&router, &fixture(), "POST", "/4/test?worker_id=7&slug=123").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["exit_ip"], "label_B");
    let (status, _) = call(&router, &fixture(), "POST", "/4/test?worker_id=x").await;
    assert_eq!(status, 422);
}
