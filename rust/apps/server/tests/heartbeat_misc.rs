//! End-to-end tests for offline worker bell text and the `cashpilot_heartbeats_total` counter.

use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const FLEET_KEY: &str = "fixture-fleet-key-misc-test";
const ADMIN_KEY: &str = "fixture-admin-key-misc-test";
const METRICS_TOKEN: &str = "fixture-metrics-token-misc-test";

fn test_store() -> (tempfile::TempDir, Arc<ServerStore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .expect("open store");
    (dir, Arc::new(store))
}

fn build_test_routers(
    store: Arc<ServerStore>,
    metrics_enabled: bool,
) -> cashpilot_server::router::ServerRouters {
    let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
    build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("fixture-secret-key-misc-test"),
        bearer: BearerKeys {
            fleet: Some(Secret::new(FLEET_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            readonly: None,
            metrics: Some(Secret::new(METRICS_TOKEN)),
        },
        session_epoch: 1.0,
        secure_cookie: SecureCookiePolicy::Never,
        trusted_proxy: false,
        base_path_proxies: Vec::new(),
        metrics_enabled,
        fleet_tls_enabled: true,
        collect_interval_minutes: 60,
        scheduler: None,
        rates: None,
        fixed_now: Some(now),
    })
    .expect("build routers")
}

async fn send_heartbeat(
    routers: &cashpilot_server::router::ServerRouters,
    payload: Value,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let resp = routers.fleet.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn offline_worker_bell_uses_offline_since_text_and_clears_on_heartbeat() {
    let (_dir, store) = test_store();
    let routers = build_test_routers(store.clone(), false);

    // Register worker via real heartbeat
    let (st, body) = send_heartbeat(
        &routers,
        json!({
            "name": "garage-pi",
            "client_id": "cid-garage-pi",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wid = body["worker_id"].as_i64().unwrap();

    // Mark worker offline with a known last_heartbeat timestamp
    store
        .with_connection(|conn| {
            conn.execute(
                "UPDATE workers SET status = 'offline', last_heartbeat = '2026-06-01 11:30:00' WHERE id = ?1",
                [wid],
            )
        })
        .unwrap();

    // English bell
    let req = Request::builder()
        .method("GET")
        .uri("/api/collector-alerts")
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .body(Body::empty())
        .unwrap();
    let resp = routers.ui.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bell: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let worker_entry = bell["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "worker")
        .expect("worker entry in bell");
    assert_eq!(worker_entry["platform"], "garage-pi");
    assert!(
        worker_entry["error"]
            .as_str()
            .unwrap_or("")
            .contains("Offline since 2026-06-01 11:30:00 UTC"),
        "expected alert.worker.offline_since text, got: {}",
        worker_entry["error"]
    );
    assert!(
        worker_entry["focus_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "expected focus_id on worker bell entry"
    );

    // Spanish bell via Accept-Language
    let req = Request::builder()
        .method("GET")
        .uri("/api/collector-alerts")
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .header(header::ACCEPT_LANGUAGE, "es")
        .body(Body::empty())
        .unwrap();
    let resp = routers.ui.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bell_es: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let worker_es = bell_es["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "worker")
        .expect("worker entry in Spanish bell");
    assert!(
        worker_es["error"]
            .as_str()
            .unwrap_or("")
            .contains("2026-06-01 11:30:00"),
        "expected localized offline_since with timestamp, got: {}",
        worker_es["error"]
    );

    // Worker comes back online via real heartbeat -> offline entry disappears from bell
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "garage-pi",
            "client_id": "cid-garage-pi",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let req = Request::builder()
        .method("GET")
        .uri("/api/collector-alerts")
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .body(Body::empty())
        .unwrap();
    let resp = routers.ui.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bell_online: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert!(
        !bell_online["alerts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "worker"),
        "online worker must not remain in bell: {bell_online}"
    );
}

#[tokio::test]
async fn heartbeat_increments_cashpilot_heartbeats_total_metric() {
    let (_dir, store) = test_store();
    let routers = build_test_routers(store.clone(), true);

    for _ in 0..2 {
        let (st, _) = send_heartbeat(
            &routers,
            json!({
                "name": "metric-box-unique",
                "client_id": "cid-metric-box",
                "system_info": {"os": "linux", "containers_listed": true},
                "containers": []
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let req = Request::builder()
        .method("GET")
        .uri("/metrics")
        .header(header::AUTHORIZATION, format!("Bearer {METRICS_TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let resp = routers.ui.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let text = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        text.contains("cashpilot_heartbeats_total{worker=\"metric-box-unique\"} 2.0"),
        "expected cashpilot_heartbeats_total counter = 2.0, got:\n{text}"
    );
}
