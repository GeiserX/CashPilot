use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_contracts::{PROTOCOL_VERSION, VersionComparison, VersionInfo, compare_protocol};
use cashpilot_health::version_routes;
use serde_json::Value;
use tower::ServiceExt;

#[test]
fn protocol_comparison_warns_only_on_mismatch() {
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(
        compare_protocol(PROTOCOL_VERSION, Some(1)),
        VersionComparison::SameSeries
    );
    assert_eq!(
        compare_protocol(PROTOCOL_VERSION, Some(2)),
        VersionComparison::Skewed
    );
    assert_eq!(
        compare_protocol(PROTOCOL_VERSION, Some(0)),
        VersionComparison::Skewed
    );
    // Missing protocol (3.7 worker, Desktop 2.3) is Unknown: no false warning.
    assert_eq!(
        compare_protocol(PROTOCOL_VERSION, None),
        VersionComparison::Unknown
    );
}

#[tokio::test]
async fn get_api_version_returns_product_version_protocol_features() {
    let app = version_routes(VersionInfo::server(
        "4.0.0",
        vec!["fleet_tls".into(), "protocol_v1".into()],
    ));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/version")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024 * 64).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["product"], "cashpilot-server");
    assert_eq!(json["version"], "4.0.0");
    assert_eq!(json["protocol"], 1);
    assert_eq!(
        json["features"],
        serde_json::json!(["fleet_tls", "protocol_v1"])
    );

    // Non-GET returns 405 Method Not Allowed with Allow: GET.
    let post = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/version")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(post.headers().get(header::ALLOW).unwrap(), "GET");
}
