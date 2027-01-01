//! Recorded on synthetic inputs with CashPilot 4.0.7 at 93dda27bb.
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_metrics_api::{Caller, Fixture, routes};
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
async fn pinned_registry_and_text_encoder() {
    let inputs: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("golden_inputs.json")).unwrap();
    let bodies = [
        include_bytes!("golden_empty.prom").as_slice(),
        include_bytes!("golden_populated.prom").as_slice(),
    ];
    let media_type = "text/plain; version=1.0.0; charset=utf-8";
    let app = routes();
    let total = inputs.len();
    assert_eq!(bodies.len(), total);
    let mut matched = 0;
    for (mut fixture, expected) in inputs.into_iter().zip(bodies) {
        fixture["enabled"] = json!(true);
        let request = Request::builder()
            .uri("/metrics")
            .extension(Fixture(fixture))
            .extension(Caller {
                uid: 7,
                role: "reader".into(),
            })
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], media_type);
        let bytes = to_bytes(response.into_body(), 128 * 1024).await.unwrap();
        assert_metric_bytes(bytes.as_ref(), expected);
        matched += 1;
    }
    assert_eq!(matched, total);
    assert!(matched > 0);
    println!("\nserver GET /metrics success=1 full=1 cases={matched}/{total}");
}

fn assert_metric_bytes(actual: &[u8], expected: &[u8]) {
    assert!(actual == expected, "Prometheus output changed");
}

#[test]
#[should_panic(expected = "Prometheus output changed")]
fn rejects_changed_metric_byte() {
    let expected = include_bytes!("golden_empty.prom");
    let mut changed = expected.to_vec();
    changed[0] = b'!';
    assert_metric_bytes(&changed, expected);
}
