//! Offline differential with the pinned collector and its Python text encoder.
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_metrics_api::{Caller, Fixture, routes};
use serde_json::json;
use std::process::{Command, Stdio};
use tower::ServiceExt;

#[tokio::test]
#[ignore = "needs CASHPILOT_SERVER_REFERENCE at 1e104ddb and Python with prometheus-client 0.26.0"]
async fn pinned_registry_and_text_encoder() {
    let inputs = [
        json!({}),
        json!({
            "created_at":50.25, "now":100, "uptime_seconds":49.75,
            "counters":[
                {"name":"http_requests_total","labels":{"method":"GET","path":"/static/demo.css","status":"200"},"value":2},
                {"name":"http_requests_total","labels":{"method":"GET","path":"/api/workers/2","status":"200"},"value":3},
                {"name":"heartbeats_total","labels":{"worker":"x\\y\n\"z"},"value":1},
                {"name":"collection_timeouts_total","value":4}
            ],
            "observations":[
                {"name":"http_request_duration_seconds","labels":{"method":"GET","path":"/static/demo.css"},"value":0.01},
                {"name":"collection_duration_seconds","value":300},
                {"name":"collection_duration_seconds","value":301}
            ],
            "workers":[{"name":"sample","status":"online","last_heartbeat":"1970-01-01 00:01:00",
                        "containers":"[{\"slug\":\"a\",\"status\":\"running\",\"cpu_percent\":0,\"memory_mb\":9}]"},
                       {"name":"other","status":"offline","last_heartbeat":"bad","client_id":"stable"}],
            "version":"4.0.0",
            "earnings_summary":[{"platform":"a","balance":2.5},{"platform":"b","balance":3,"currency":"UNKNOWN"},
                                {"platform":"c","balance":20,"currency":"MYST","priced_usd":1.5},
                                {"platform":"g","balance":7,"currency":"GRASS","priced_usd":9}],
            "deployments":[{}],"services_available_total":3,"health_scores":[{"slug":"a","score":75,"uptime_pct":80}]
        }),
    ];
    let mut child = Command::new(std::env::var_os("PYTHON").unwrap_or_else(|| "python3".into()))
        .args(["-IB", "tests/server_reference.py"])
        .arg(std::env::var_os("CASHPILOT_SERVER_REFERENCE").expect("server checkout"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &inputs).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    let (media_type, bodies): (String, Vec<String>) =
        serde_json::from_slice(&result.stdout).unwrap();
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
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            media_type.as_str()
        );
        let bytes = to_bytes(response.into_body(), 128 * 1024).await.unwrap();
        assert_eq!(bytes.as_ref(), expected.as_bytes());
        matched += 1;
    }
    assert_eq!(matched, total);
    assert!(matched > 0);
    println!("\nserver GET /metrics success=1 full=1 cases={matched}/{total}");
}
