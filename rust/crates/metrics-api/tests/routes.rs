use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use cashpilot_metrics_api::{Caller, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn request(
    method: &str,
    uri: &str,
    fixture: Value,
    caller: bool,
) -> (StatusCode, HeaderMap, String) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .extension(Fixture(fixture));
    if caller {
        req = req.extension(Caller {
            uid: 7,
            role: "reader".into(),
        });
    }
    let response = routes()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 128 * 1024).await.unwrap();
    (
        parts.status,
        parts.headers,
        String::from_utf8(bytes.to_vec()).unwrap(),
    )
}

#[tokio::test]
async fn disabled_is_unmounted_and_denial_is_plain() {
    for data in [json!({}), json!({"enabled":"on"}), json!({"enabled":false})] {
        let (status, _, body) = request("GET", "/metrics", data, false).await;
        assert_eq!(status, 404);
        assert_eq!(body, r#"{"detail":"Not Found"}"#);
    }
    for (data, caller) in [
        (json!({"enabled":true}), false),
        (json!({"enabled":"YES","authorized":false}), true),
    ] {
        let (status, headers, body) = request("GET", "/metrics", data, caller).await;
        assert_eq!(status, 401);
        assert!(!headers.contains_key(header::CONTENT_TYPE));
        assert_eq!(body, "Unauthorized");
    }
}

#[tokio::test]
async fn only_get_with_optional_slash_redirect() {
    let data = json!({"enabled": "1"});
    let (status, headers, _) = request("GET", "/metrics/?x=1", data.clone(), true).await;
    assert_eq!(status, 307);
    assert_eq!(headers[header::LOCATION], "/metrics?x=1");
    for method in ["POST", "HEAD"] {
        let (status, headers, _) = request(method, "/metrics", data.clone(), true).await;
        assert_eq!(status, 405);
        assert_eq!(headers[header::ALLOW], "GET");
    }
}

#[tokio::test]
async fn empty_registry_keeps_metadata_and_unlabelled_defaults() {
    let (status, headers, body) = request("GET", "/metrics", json!({"enabled":"True"}), true).await;
    assert_eq!(status, 200);
    assert_eq!(
        headers[header::CONTENT_TYPE],
        "text/plain; version=1.0.0; charset=utf-8"
    );
    assert!(body.starts_with("# HELP cashpilot_info CashPilotClub build information\n# TYPE cashpilot_info gauge\ncashpilot_info{title=\"CashPilotClub\",version=\"dev\"} 1.0\n"));
    assert!(body.contains("# TYPE cashpilot_http_requests_total counter\n"));
    assert!(!body.contains("cashpilot_http_requests_total{"));
    assert!(body.contains("cashpilot_collection_duration_seconds_bucket{le=\"+Inf\"} 0.0\n"));
    assert!(body.contains("cashpilot_collection_timeouts_total 0.0\n"));
    assert!(body.ends_with("# TYPE cashpilot_login_captcha_failed_total counter\n"));
}

#[tokio::test]
async fn counters_normalize_paths_and_histograms_are_cumulative() {
    let data = json!({
        "enabled":true,"created_at":100.25,
        "counters":[
            {"name":"http_requests_total","labels":{"method":"GET","path":"/api/workers/1/jobs","status":"200"},"value":3},
            {"name":"http_requests_total","labels":{"method":"GET","path":"/api/workers/2/jobs","status":"200"},"value":2},
            {"name":"http_requests_total","labels":{"method":"GET","path":"/metrics","status":"200"},"value":7},
            {"name":"heartbeats_total","labels":{"worker":"a\"b\\c\nd","extra":"unused"},"value":2},
            {"name":"login_rate_limited_total","value":-1}
        ],
        "observations":[
            {"name":"collection_duration_seconds","value":5},
            {"name":"collection_duration_seconds","value":305},
            {"name":"http_request_duration_seconds","labels":{"method":"POST","path":"/api/services/alpha/stop"},"value":0.01}
        ]
    });
    let (_, _, body) = request("GET", "/metrics", data, true).await;
    for sample in [
        r#"cashpilot_http_requests_total{method="GET",path="/api/workers/{id}/jobs",status="200"} 5.0"#,
        r#"cashpilot_heartbeats_total{worker="a\"b\\c\nd"} 2.0"#,
        "cashpilot_login_rate_limited_total 0.0",
        r#"cashpilot_collection_duration_seconds_bucket{le="1.0"} 0.0"#,
        r#"cashpilot_collection_duration_seconds_bucket{le="5.0"} 1.0"#,
        r#"cashpilot_collection_duration_seconds_bucket{le="300.0"} 1.0"#,
        r#"cashpilot_collection_duration_seconds_bucket{le="+Inf"} 2.0"#,
        "cashpilot_collection_duration_seconds_count 2.0",
        "cashpilot_collection_duration_seconds_sum 310.0",
        "cashpilot_collection_duration_seconds_created 100.25",
        r#"cashpilot_http_request_duration_seconds_bucket{le="0.01",method="POST",path="/api/services/{slug}/stop"} 1.0"#,
    ] {
        assert!(body.lines().any(|line| line == sample), "{sample}");
    }
    assert!(!body.contains("unused"));
    assert!(!body.contains("/metrics"));
}

#[tokio::test]
async fn refresh_distinguishes_absent_measurements_from_zero() {
    let data = json!({
        "enabled":true,"now":80,"services_available_total":5,
        "workers":[
            {"name":"first","status":"online","last_heartbeat":"1970-01-01 00:01:00","system_info":{"docker_available":true},
             "containers":[{"slug":"one","status":"running","cpu_percent":0,"memory_mb":7},
                           {"slug":"two","status":"running","cpu_percent":null,"memory_mb":3},
                           {"slug":"three","status":"running","cpu_percent":0,"memory_mb":0}]},
            {"name":"second","client_id":"stable","status":"offline","last_heartbeat":"invalid","containers":[{"slug":"ignored"}]}
        ],
        "earnings_summary":[{"platform":"one","balance":2},{"platform":"two","balance":2,"currency":"EUR"},{"platform":"three","balance":100,"currency":"UNKNOWN"}],
        "fiat":{"EUR":0.5},"deployments":[{},{}],"health_scores":[{"slug":"one","score":88,"uptime_pct":null}]
    });
    let (_, _, body) = request("GET", "/metrics", data, true).await;
    for sample in [
        r#"cashpilot_workers_total{status="online"} 1.0"#,
        r#"cashpilot_containers_total{node="first",status="running"} 3.0"#,
        r#"cashpilot_worker_last_heartbeat_seconds{worker="first"} 20.0"#,
        r#"cashpilot_worker_heartbeat_unparseable_total{worker="stable"} 1.0"#,
        r#"cashpilot_worker_containers_count{worker="second"} 0.0"#,
        r#"cashpilot_container_cpu_percent{node="first",service="one"} 0.0"#,
        "cashpilot_earnings_total_usd 6.0",
        "cashpilot_services_available_total 5.0",
        "cashpilot_services_deployed_total 2.0",
        r#"cashpilot_health_score{service="one"} 88.0"#,
    ] {
        assert!(body.lines().any(|line| line == sample), "{sample}");
    }
    assert_eq!(body.matches("cashpilot_container_memory_mb{").count(), 1);
    assert!(!body.contains("cashpilot_health_uptime_percent{"));
    assert!(!body.contains("ignored"));
    assert!(!body.contains("cashpilot_earnings_balance_usd{platform=\"three\"}"));
}

#[tokio::test]
async fn earnings_sum_holdings_per_platform_and_prefer_current_quotes() {
    let data = json!({
        "enabled":true, "crypto_usd":{"XMR":100},
        "earnings_summary":[
            {"platform":"pool","balance":5.25},
            {"platform":"other","balance":3.5,"currency":"USD"},
            {"platform":"pool","balance":2,"currency":"XMR","priced_usd":90},
            {"platform":"pool","balance":20,"currency":"MYST","priced_usd":1},
            {"platform":"pool","balance":8,"currency":"UNKNOWN"}
        ]
    });
    let (status, _, body) = request("GET", "/metrics", data, true).await;
    assert_eq!(status, 200);
    assert_eq!(
        body.lines()
            .filter(|s| s.starts_with("cashpilot_earnings_"))
            .collect::<Vec<_>>(),
        [
            r#"cashpilot_earnings_balance{currency="USD",platform="pool"} 5.25"#,
            r#"cashpilot_earnings_balance{currency="USD",platform="other"} 3.5"#,
            r#"cashpilot_earnings_balance{currency="XMR",platform="pool"} 2.0"#,
            r#"cashpilot_earnings_balance{currency="MYST",platform="pool"} 20.0"#,
            r#"cashpilot_earnings_balance{currency="UNKNOWN",platform="pool"} 8.0"#,
            r#"cashpilot_earnings_balance_usd{platform="pool"} 206.25"#,
            r#"cashpilot_earnings_balance_usd{platform="other"} 3.5"#,
            "cashpilot_earnings_total_usd 209.75",
        ]
    );
}

#[tokio::test]
async fn earnings_keep_zero_valuations_and_exclude_unpriced_holdings_from_usd() {
    let data = json!({
        "enabled":true,
        "earnings_summary":[
            {"platform":"empty","balance":0,"priced_usd":7},
            {"platform":"stored","balance":9,"currency":"MYST","priced_usd":0},
            {"platform":"missing","balance":3,"currency":"UNKNOWN","priced_usd":null},
            {"platform":"points","balance":10,"currency":"GRASS","priced_usd":15}
        ]
    });
    let (status, _, body) = request("GET", "/metrics", data, true).await;
    assert_eq!(status, 200);
    assert_eq!(
        body.lines()
            .filter(|s| s.starts_with("cashpilot_earnings_"))
            .collect::<Vec<_>>(),
        [
            r#"cashpilot_earnings_balance{currency="USD",platform="empty"} 0.0"#,
            r#"cashpilot_earnings_balance{currency="MYST",platform="stored"} 9.0"#,
            r#"cashpilot_earnings_balance{currency="UNKNOWN",platform="missing"} 3.0"#,
            r#"cashpilot_earnings_balance{currency="GRASS",platform="points"} 10.0"#,
            r#"cashpilot_earnings_balance_usd{platform="empty"} 0.0"#,
            r#"cashpilot_earnings_balance_usd{platform="stored"} 0.0"#,
            "cashpilot_earnings_total_usd 0.0",
        ]
    );
}
