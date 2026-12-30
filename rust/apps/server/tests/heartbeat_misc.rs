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

/// The one worker's containers and system_info as `GET /api/workers` answers them.
async fn listed_worker(routers: &cashpilot_server::router::ServerRouters) -> Value {
    let req = Request::builder()
        .uri("/api/workers")
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .body(Body::empty())
        .unwrap();
    let resp = routers.ui.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let list: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    list[0].clone()
}

#[tokio::test]
async fn heartbeat_keeps_every_status_word_and_figure_a_worker_sends() {
    let (_dir, store) = test_store();
    let routers = build_test_routers(store, false);
    let words = [
        "created",
        "running",
        "paused",
        "restarting",
        "removing",
        "exited",
        "dead",
        "configured",
        "initialized",
        "stopping",
        "stopped",
        "unknown",
        "missing",
        "",
    ];
    let mut containers: Vec<Value> = words
        .iter()
        .enumerate()
        .map(|(i, word)| {
            json!({"slug": "honeygain", "name": "c", "status": word, "cpu_percent": 1.25,
                   "memory_mb": 64.5, "instance": i + 1, "net_rx_bytes": 7, "deployed_by": "box"})
        })
        .collect();
    // Stats that could not be read, and the phone's short form.
    containers.push(
        json!({"slug": "honeygain", "status": "exited", "cpu_percent": null, "memory_mb": null}),
    );
    containers.push(
        json!({"slug": "honeygain", "name": "p", "status": "stopped", "image": "",
                           "labels": {"cashpilot.managed": "true"}}),
    );
    let proxied = json!([{"slug": "honeygain", "proxy_id": 3, "status": "missing",
                          "tunnel_status": "running", "cpu_percent": 0.5, "memory_mb": 12.0}]);
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "box", "client_id": "cid-box", "containers": containers,
            "system_info": {"os": "linux", "containers_listed": true, "proxied": proxied},
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let worker = listed_worker(&routers).await;
    assert_eq!(worker["containers"], json!(containers));
    assert_eq!(worker["system_info"]["proxied"], proxied);
}

#[tokio::test]
async fn heartbeat_with_unexpected_container_values_is_accepted_with_neutral_ones() {
    let (_dir, store) = test_store();
    let routers = build_test_routers(store, false);
    let (st, _) = send_heartbeat(
        &routers,
        json!({
            "name": "box", "client_id": "cid-box",
            "containers": [
                {"slug": "honeygain", "status": "half <b>open</b>", "cpu_percent": "much",
                 "memory_mb": {"mb": 1}, "instance": "<b>2</b>"},
                {"slug": "honeygain", "status": " Running ", "cpu_percent": "1.5",
                 "memory_mb": "20", "instance": "2"},
                {"slug": "honeygain", "status": 7, "cpu_percent": "NaN", "instance": [2]},
            ],
            "system_info": {
                "os": "linux", "containers_listed": true,
                "proxied": [{"slug": "honeygain", "proxy_id": 3, "status": "<b>up</b>",
                             "tunnel_status": "<b>up</b>", "routed": true}],
            },
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let worker = listed_worker(&routers).await;
    assert_eq!(
        worker["containers"],
        json!([
            {"slug": "honeygain", "status": "unknown", "cpu_percent": null,
             "memory_mb": null, "instance": null},
            {"slug": "honeygain", "status": "running", "cpu_percent": 1.5,
             "memory_mb": 20.0, "instance": 2},
            {"slug": "honeygain", "status": "unknown", "cpu_percent": null, "instance": null},
        ])
    );
    let copy = &worker["system_info"]["proxied"][0];
    assert_eq!(copy["status"], "unknown");
    assert_eq!(copy["tunnel_status"], "unknown");
}

/// Every `currency:` in the catalog.
fn catalog_currencies(dir: &std::path::Path, found: &mut std::collections::BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            catalog_currencies(&path, found);
        } else if path.extension().is_some_and(|e| e == "yml") {
            let text = std::fs::read_to_string(&path).unwrap();
            found.extend(
                text.lines()
                    .filter_map(|line| line.trim().strip_prefix("currency:"))
                    .map(|code| code.trim().trim_matches(['"', '\'']).to_owned()),
            );
        }
    }
}

#[tokio::test]
async fn earnings_import_takes_currency_codes_and_skips_other_text() {
    let (_dir, store) = test_store();
    let routers = build_test_routers(store.clone(), false);
    let (st, body) = send_heartbeat(&routers, json!({"name": "box", "client_id": "cid-box"})).await;
    assert_eq!(st, StatusCode::OK);
    let key = body["worker_key"].as_str().expect("own key").to_owned();
    let import = async |readings: Value| -> Value {
        let req = Request::post("/api/workers/earnings-import")
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"client_id": "cid-box", "readings": readings}).to_string(),
            ))
            .unwrap();
        let resp = routers.fleet.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap()
    };

    let mut codes = std::collections::BTreeSet::from(
        [
            "GRASS",
            "POINTS",
            "PTS",
            "STORJ",
            "1INCH",
            "USDT-TRC20",
            "USDC.E",
            "btc",
            " eur ",
            "",
        ]
        .map(str::to_owned),
    );
    let services = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    catalog_currencies(&services, &mut codes);
    assert!(codes.contains("MYST") && codes.contains("P2P"));
    let first = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    let readings: Vec<Value> = codes
        .iter()
        .zip(first.iter_days())
        .map(|(code, day)| {
            json!({"slug": "honeygain", "balance": 1.5, "currency": code, "date": day.to_string()})
        })
        .collect();
    let res = import(json!(readings)).await;
    assert_eq!(res["imported"], codes.len());
    assert_eq!(res["skipped"], json!([]));

    // The batch goes on without that service. Desktop checks that `imported` and the
    // readings of the skipped services add up to what it sent, so both of its readings count.
    let res = import(json!([
        {"slug": "earnapp", "balance": 1.0, "currency": "<b>usd</b>", "date": "2026-05-01"},
        {"slug": "earnapp", "balance": 2.0, "currency": "USD", "date": "2026-05-02"},
        {"slug": "honeygain", "balance": 3.0, "currency": "USD", "date": "2026-05-02"},
    ]))
    .await;
    assert_eq!(res["imported"], 1);
    assert_eq!(res["skipped"], json!(["earnapp"]));
    let kept: i64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM earnings WHERE platform = 'earnapp'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(kept, 0);
}
