use axum::{
    Extension,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
    response::Response,
};
use cashpilot_worker_api::{Authorized, Fixture, routes};
use serde_json::{Value, json};
use tower::ServiceExt;

const STATUS: &str = "/api/status";
const CONTAINERS: &str = "/api/containers";

async fn request(method: Method, path: &str, fixture: Value) -> Response {
    routes()
        .layer(Extension(Authorized))
        .layer(Extension(Fixture(fixture)))
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn get(path: &str, inventory: &Value, expected: StatusCode) -> Value {
    let response = request(Method::GET, path, json!({"inventory": inventory})).await;
    assert_eq!(response.status(), expected);
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn empty_fixture_has_no_containers_and_all_flags_are_false() {
    for (path, expected) in [
        (CONTAINERS, json!([])),
        (
            STATUS,
            json!({
                "name":"worker", "client_id":"fixture-worker", "docker_available":false,
                "ui_connected":false, "proxied_only":false, "container_count":0, "running_count":0
            }),
        ),
    ] {
        let response = request(Method::GET, path, json!({})).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn fresh_cache_preserves_order_missing_fields_nulls_and_exact_running_count() {
    let entries = json!([
        {"slug":"demo","instance":2,"status":"running","net_rx_bytes":null},
        {"slug":"demo","instance":1,"status":"Running","memory_mb":3.5},
        {"slug":"other","status":"running "},
        {"slug":"no-state"},
        {"status":null}
    ]);
    let input = json!({
        "name":"lab", "client_id":"sample", "docker_available":false,
        "ui_connected":true, "proxied_only_env":" YES ",
        "cache":{"entries":entries,"age_seconds":599.999},
        "light":{"listing_failed":true}
    });
    assert_eq!(get(CONTAINERS, &input, StatusCode::OK).await, entries);
    assert_eq!(
        get(STATUS, &input, StatusCode::OK).await,
        json!({
            "name":"lab", "client_id":"sample", "docker_available":false,
            "ui_connected":true, "proxied_only":true, "container_count":5, "running_count":1
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn proxied_only_uses_current_operator_setting() {
    for (setting, expected) in [
        ("1", true),
        ("True", true),
        (" yes ", true),
        ("ON\n", true),
        ("enabled", false),
        ("0", false),
        ("false", false),
        ("", false),
    ] {
        let input = json!({"proxied_only_env":setting,"docker_available":true});
        let body = get(STATUS, &input, StatusCode::OK).await;
        assert_eq!(body["proxied_only"], expected, "{setting:?}");
        assert_eq!(body["docker_available"], true);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn runtime_error_becomes_list_detail_but_status_still_reads_flags() {
    let input = json!({"runtime_error":"no docker","docker_available":true,"ui_connected":true,
        "proxied_only_env":"on","cache":{"entries":[{"status":"running"}]}});
    assert_eq!(
        get(CONTAINERS, &input, StatusCode::SERVICE_UNAVAILABLE).await,
        json!({"detail":"no docker"})
    );
    assert_eq!(
        get(STATUS, &input, StatusCode::OK).await,
        json!({
            "name":"worker", "client_id":"fixture-worker", "docker_available":true,
            "ui_connected":true, "proxied_only":true, "container_count":0, "running_count":0
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unexpected_error_is_caught_only_by_status() {
    let input = json!({"unexpected_error":true});
    let status = get(STATUS, &input, StatusCode::OK).await;
    assert_eq!(status["container_count"], 0);
    assert_eq!(status["running_count"], 0);
    let response = request(Method::GET, CONTAINERS, json!({"inventory":input})).await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(&bytes[..], b"Internal Server Error");
}

#[tokio::test(flavor = "current_thread")]
async fn cache_at_ten_minutes_or_empty_uses_light_rows_without_full_stats() {
    for cache in [
        json!({"age_seconds":600, "entries":[{"slug":"old"}]}),
        json!({"age_seconds":0, "entries":[]}),
    ] {
        let input = json!({"cache":cache, "light":{"managed":[{
            "id":"abcdef","short_id":"abc","name":"local","image_id":"img","instance":"0",
            "status":"running","exit_code":0,"advertised_address":"","held_reason":{"key":"unused"}
        }]}});
        assert_eq!(
            get(CONTAINERS, &input, StatusCode::OK).await,
            json!([{
                "container_id":"abc","name":"local","slug":"unknown","image":"img",
                "status":"running","runtime":null,"network":null,"instance":1,"category":"",
                "deployed_by":"unknown","created":"","cpu_percent":0.0,"memory_mb":0.0
            }])
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn image_scan_deduplicates_by_id_keeps_copies_and_never_adopts_a_tunnel() {
    let input = json!({"light":{
        "managed":[
            {"id":"a","slug":"one","name":"local","status":"running","instance":"2","image":"repo:1"},
            {"id":"p","proxied":true},
            {"id":"bad","unreadable":true}
        ],
        "image_map":{"repo":"one","repo:2":"two"},
        "candidates":[
            {"id":"p","image":"repo:1"},{"id":"a","image":"repo:1"},
            {"id":"bad","image":"repo:1"},{"id":"unmatched","image":"other"},
            {"id":"b","image":"repo@sha256:abc","name":"manual","status":"running",
              "advertised_address":"node.example:90","instance":7,"held":"ignored"},
            {"id":"b","image":"repo:2"},
            {"id":"c","image":"repo:2","name":"tagged","status":"exited"}
        ]
    }});
    let rows = get(CONTAINERS, &input, StatusCode::OK).await;
    assert_eq!(rows.as_array().unwrap().len(), 3);
    assert_eq!(rows[0]["container_id"], "a");
    assert_eq!(rows[0]["instance"], 2);
    assert_eq!(
        rows[1],
        json!({
            "container_id":"b","slug":"one","name":"manual","image":"repo@sha256:abc",
            "status":"running","advertised_address":"node.example:90","deployed_by":"external",
            "created":"","category":"","runtime":null,"network":null,"cpu_percent":0.0,"memory_mb":0.0
        })
    );
    assert_eq!(rows[2]["slug"], "two");
    let status = get(STATUS, &input, StatusCode::OK).await;
    assert_eq!(status["container_count"], 3);
    assert_eq!(status["running_count"], 2);
}

#[tokio::test(flavor = "current_thread")]
async fn stopped_managed_rows_keep_guard_and_stop_facts_and_omit_zero_dates() {
    let mut input = json!({"light":{"managed":[{
        "id":"a","name":"local","slug":"one","image":"repo","status":"dead","instance":"invalid",
        "deployed_by":"worker","shape":{"ports":[]},"finished_at":"0001-01-01T00:00:00Z",
        "exit_code":0,"restart_policy":"","held":"paused","held_reason":{"key":"pause"}
    }]}});
    let rows = get(CONTAINERS, &input, StatusCode::OK).await;
    assert_eq!(rows[0]["instance"], 1);
    assert_eq!(rows[0]["exit_code"], 0);
    assert_eq!(rows[0]["restart_policy"], "no");
    assert!(rows[0].get("finished_at").is_none());
    assert_eq!(rows[0]["shape"], json!({"ports":[]}));
    assert_eq!(rows[0]["held"], "paused");
    assert_eq!(rows[0]["held_reason"], json!({"key":"pause"}));
    input["light"]["drift_warnings"] = json!(false);
    let rows = get(CONTAINERS, &input, StatusCode::OK).await;
    assert!(rows[0].get("shape").is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn failed_scan_discards_partial_results_without_raising_a_runtime_error() {
    let mut input = json!({"light":{"managed":[{"id":"a","name":"local","status":"running"}],
        "external_failed":true}});
    let rows = get(CONTAINERS, &input, StatusCode::OK).await;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    input["light"]["image_map"] = json!({"repo":"one"});
    assert_eq!(get(CONTAINERS, &input, StatusCode::OK).await, json!([]));
    input["light"]["external_failed"] = json!(false);
    input["light"]["listing_failed"] = json!(true);
    assert_eq!(get(CONTAINERS, &input, StatusCode::OK).await, json!([]));
}

#[tokio::test(flavor = "current_thread")]
async fn inventory_only_accepts_get() {
    for path in [STATUS, CONTAINERS] {
        for method in [Method::HEAD, Method::POST] {
            assert_eq!(
                request(method, path, json!({})).await.status(),
                StatusCode::METHOD_NOT_ALLOWED
            );
        }
    }
}
