//! End-to-end and differential tests for per-container usage recording on heartbeat.
//!
//! All usage rows in these tests come from real `POST /api/workers/heartbeat` requests
//! (or direct `record_usage` differential comparisons against 3.x), never hand-made inserts.

use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_collectors_live::transport::{EndpointOverrides, HttpClient};
use cashpilot_config::{ServerSettings, secrets::Secret};
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{
    ServerJobs,
    jobs::{activity_hourly::run_activity_hourly_at, health_check::run_health_check_at},
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const FLEET_KEY: &str = "fixture-fleet-key-usage-test";
const ADMIN_KEY: &str = "fixture-admin-key-usage-test";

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

fn router_at(
    store: Arc<ServerStore>,
    now: DateTime<Utc>,
) -> cashpilot_server::router::ServerRouters {
    build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("fixture-secret-key-usage-test"),
        bearer: BearerKeys {
            fleet: Some(Secret::new(FLEET_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            readonly: None,
            metrics: None,
        },
        session_epoch: 1.0,
        secure_cookie: SecureCookiePolicy::Never,
        trusted_proxy: false,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: true,
        collect_interval_minutes: 60,
        scheduler: None,
        rates: None,
        fixed_now: Some(now),
    })
    .expect("build routers")
}

async fn send_heartbeat(
    store: &Arc<ServerStore>,
    now: DateTime<Utc>,
    payload: Value,
) -> (StatusCode, Value) {
    let routers = router_at(store.clone(), now);
    let req = Request::builder()
        .method("POST")
        .uri("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let resp = routers.fleet.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

async fn get_usage(store: &Arc<ServerStore>, now: DateTime<Utc>, days: i32) -> (StatusCode, Value) {
    let routers = router_at(store.clone(), now);
    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/usage?days={days}"))
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
        .body(Body::empty())
        .unwrap();
    let resp = routers.ui.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[derive(Debug, PartialEq)]
struct HourlyRow {
    worker_id: i64,
    container: String,
    hour: i64,
    slug: String,
    beats: i64,
    cpu_sum: f64,
    cpu_n: i64,
    mem_sum: f64,
    mem_n: i64,
    rx_bytes: Option<i64>,
    tx_bytes: Option<i64>,
    net_seconds: f64,
    no_counters: i64,
    traffic_lost: i64,
}

fn read_hourly(store: &ServerStore) -> Vec<HourlyRow> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT worker_id, container, hour, slug, beats, cpu_sum, cpu_n, mem_sum, mem_n, \
                 rx_bytes, tx_bytes, net_seconds, no_counters, traffic_lost \
                 FROM usage_hourly ORDER BY worker_id, container, hour",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(HourlyRow {
                    worker_id: r.get(0)?,
                    container: r.get(1)?,
                    hour: r.get(2)?,
                    slug: r.get(3)?,
                    beats: r.get(4)?,
                    cpu_sum: r.get(5)?,
                    cpu_n: r.get(6)?,
                    mem_sum: r.get(7)?,
                    mem_n: r.get(8)?,
                    rx_bytes: r.get(9)?,
                    tx_bytes: r.get(10)?,
                    net_seconds: r.get(11)?,
                    no_counters: r.get(12)?,
                    traffic_lost: r.get(13)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
}

fn read_counters(store: &ServerStore) -> Vec<(i64, String, i64, i64, f64)> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT worker_id, container_id, rx_bytes, tx_bytes, seen_at \
                 FROM usage_counters ORDER BY worker_id, container_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
}

#[tokio::test]
async fn heartbeat_records_usage_and_feeds_usage_route() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 10, 0, 0).unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 6, 1, 10, 1, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 6, 1, 10, 2, 0).unwrap();
    let t3 = Utc.with_ymd_and_hms(2026, 6, 1, 11, 0, 30).unwrap();

    // Beat 1: first sight -> baseline only, rx/tx NULL
    let (st, body) = send_heartbeat(
        &store,
        t0,
        json!({
            "name": "box-a",
            "client_id": "cid-a",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "honeygain",
                "name": "cashpilot-honeygain",
                "container_id": "abc111",
                "status": "running",
                "cpu_percent": 12.5,
                "memory_mb": 64.0,
                "net_rx_bytes": 1000,
                "net_tx_bytes": 2000,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "beat 1 failed: {body}");
    let wid = body["worker_id"].as_i64().unwrap();

    let rows = read_hourly(&store);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].worker_id, wid);
    assert_eq!(rows[0].beats, 1);
    assert_eq!(rows[0].rx_bytes, None);
    assert_eq!(rows[0].tx_bytes, None);
    assert_eq!(rows[0].net_seconds, 0.0);

    // Beat 2: +60s, normal increment (+500 rx, +1000 tx)
    let (st, _) = send_heartbeat(
        &store,
        t1,
        json!({
            "name": "box-a",
            "client_id": "cid-a",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "honeygain",
                "name": "cashpilot-honeygain",
                "container_id": "abc111",
                "status": "running",
                "cpu_percent": 17.5,
                "memory_mb": 70.0,
                "net_rx_bytes": 1500,
                "net_tx_bytes": 3000,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Beat 3: duplicate timestamp (same t1) -> age == 0 -> counts nothing for traffic
    let (st, _) = send_heartbeat(
        &store,
        t1,
        json!({
            "name": "box-a",
            "client_id": "cid-a",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "honeygain",
                "name": "cashpilot-honeygain",
                "container_id": "abc111",
                "status": "running",
                "cpu_percent": 15.0,
                "memory_mb": 70.0,
                "net_rx_bytes": 1500,
                "net_tx_bytes": 3000,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Beat 4: counter restart (current < previous: 200 < 1500, 400 < 3000) -> delta = current
    let (st, _) = send_heartbeat(
        &store,
        t2,
        json!({
            "name": "box-a",
            "client_id": "cid-a",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "honeygain",
                "name": "cashpilot-honeygain",
                "container_id": "abc111",
                "status": "running",
                "cpu_percent": 10.0,
                "memory_mb": 66.0,
                "net_rx_bytes": 200,
                "net_tx_bytes": 400,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Beat 5: hour rollover + new container_id under same name (first sight for new id)
    let (st, _) = send_heartbeat(
        &store,
        t3,
        json!({
            "name": "box-a",
            "client_id": "cid-a",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "honeygain",
                "name": "cashpilot-honeygain",
                "container_id": "def222",
                "status": "running",
                "cpu_percent": 20.0,
                "memory_mb": 80.0,
                "net_rx_bytes": 9000,
                "net_tx_bytes": 9000,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let rows = read_hourly(&store);
    assert_eq!(rows.len(), 2);
    // Hour 10:00
    assert_eq!(rows[0].hour, t0.timestamp());
    assert_eq!(rows[0].beats, 4);
    assert_eq!(rows[0].cpu_sum, 55.0);
    assert_eq!(rows[0].cpu_n, 4);
    assert_eq!(rows[0].mem_sum, 270.0);
    assert_eq!(rows[0].mem_n, 4);
    assert_eq!(rows[0].rx_bytes, Some(700)); // 500 + 200
    assert_eq!(rows[0].tx_bytes, Some(1400)); // 1000 + 400
    assert_eq!(rows[0].net_seconds, 120.0);
    assert_eq!(rows[0].no_counters, 0);
    assert_eq!(rows[0].traffic_lost, 0);
    // Hour 11:00 (new container_id -> first reading -> rx/tx NULL)
    assert_eq!(rows[1].hour, t0.timestamp() + 3600);
    assert_eq!(rows[1].beats, 1);
    assert_eq!(rows[1].rx_bytes, None);
    assert_eq!(rows[1].tx_bytes, None);

    // Phone worker heartbeats never record usage
    let (st, _) = send_heartbeat(
        &store,
        t3,
        json!({
            "name": "phone-1",
            "client_id": "phone-cid",
            "system_info": {"device_type": "android", "os": "android"},
            "containers": [{
                "slug": "honeygain",
                "name": "cashpilot-honeygain",
                "container_id": "p1",
                "status": "running",
                "cpu_percent": 5.0,
                "memory_mb": 30.0,
                "net_rx_bytes": 100,
                "net_tx_bytes": 100,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(read_hourly(&store).len(), 2);

    // GET /api/usage reads the heartbeat-written rows
    let (st, usage) = get_usage(&store, t3, 1).await;
    assert_eq!(st, StatusCode::OK, "GET /api/usage failed: {usage}");
    let servers = usage["servers"].as_array().expect("servers array");
    assert!(
        servers.iter().any(|w| w["name"] == "box-a"),
        "box-a missing from /api/usage servers: {servers:?}"
    );
    let hours = usage["hours"].as_array().expect("hours array");
    let idx = hours
        .iter()
        .position(|h| h.as_i64() == Some(t0.timestamp()))
        .expect("hour 10:00 in /api/usage");
    assert_eq!(usage["series"]["rx_bytes"][idx].as_i64(), Some(700));
    assert_eq!(usage["series"]["tx_bytes"][idx].as_i64(), Some(1400));
    assert!(usage["series"]["cpu_percent"][idx].as_f64().unwrap() > 13.0);
}

#[tokio::test]
async fn heartbeat_usage_drives_stall_alert_and_byte_spike_alert() {
    let (_dir, store) = test_store();
    let jobs = ServerJobs::new(
        store.as_ref().clone(),
        ServerSettings::parse(|_| None).expect("settings"),
        HttpClient::new(std::time::Duration::from_secs(5)),
        EndpointOverrides::default(),
    );

    // 1. Traffic stall alert for honeygain (12-hour window, peer_min 10 MB/hr, share 0.05).
    // Two workers send real heartbeats across 12 completed hours:
    // peer-box sends 20 MB/hr; stalled-box sends 0 B/hr.
    let base = Utc.with_ymd_and_hms(2026, 6, 10, 0, 0, 0).unwrap();
    let mut peer_tx: i64 = 1_000_000;
    let stalled_tx: i64 = 1_000_000;

    // Seed baselines at hour -1 (23:30)
    let seed_t = base - chrono::Duration::minutes(30);
    for (name, cid, cont_id, tx) in [
        ("peer-box", "cid-peer", "c-peer-1", peer_tx),
        ("stalled-box", "cid-stalled", "c-stalled-1", stalled_tx),
    ] {
        let (st, _) = send_heartbeat(
            &store,
            seed_t,
            json!({
                "name": name,
                "client_id": cid,
                "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
                "containers": [{
                    "slug": "honeygain",
                    "name": "cashpilot-honeygain",
                    "container_id": cont_id,
                    "status": "running",
                    "net_rx_bytes": 1000,
                    "net_tx_bytes": tx,
                }]
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 12 hours of heartbeats (every 30 minutes so age <= 3600s)
    for h in 0..12 {
        for half in [0, 30] {
            let t = base + chrono::Duration::hours(h) + chrono::Duration::minutes(half);
            peer_tx += 10 * 1024 * 1024; // 20 MiB/hour
            for (name, cid, cont_id, tx) in [
                ("peer-box", "cid-peer", "c-peer-1", peer_tx),
                ("stalled-box", "cid-stalled", "c-stalled-1", stalled_tx),
            ] {
                let (st, _) = send_heartbeat(
                    &store,
                    t,
                    json!({
                        "name": name,
                        "client_id": cid,
                        "system_info": {"os": "linux", "containers_listed": true, "docker_available": true},
                        "containers": [{
                            "slug": "honeygain",
                            "name": "cashpilot-honeygain",
                            "container_id": cont_id,
                            "status": "running",
                            "net_rx_bytes": 1000,
                            "net_tx_bytes": tx,
                        }]
                    }),
                )
                .await;
                assert_eq!(st, StatusCode::OK);
            }
        }
    }

    let check_now = base + chrono::Duration::hours(12) + chrono::Duration::minutes(5);
    run_health_check_at(&jobs, check_now).await;

    let stall_alerts: Vec<(String, String)> = store
        .with_connection(|conn| {
            let mut stmt =
                conn.prepare("SELECT subject, message FROM alerts WHERE kind = 'stall'")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap();
    assert_eq!(
        stall_alerts.len(),
        1,
        "expected exactly 1 stall alert from heartbeat usage rows, got: {stall_alerts:?}"
    );
    assert!(
        stall_alerts[0].0.contains("honeygain"),
        "unexpected stall subject: {:?}",
        stall_alerts[0]
    );

    // 2. Activity byte-spike alert (needs >= 72 usable hours + 1 spike hour > 1 GiB and > 10x median).
    // Enable activity for spike-box.
    let spike_start = Utc.with_ymd_and_hms(2026, 6, 15, 0, 0, 0).unwrap();
    let (st, body) = send_heartbeat(
        &store,
        spike_start - chrono::Duration::minutes(30),
        json!({
            "name": "spike-box",
            "client_id": "cid-spike",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "earnapp",
                "name": "cashpilot-earnapp",
                "container_id": "c-spike-1",
                "status": "running",
                "net_rx_bytes": 0,
                "net_tx_bytes": 0,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let _spike_wid = body["worker_id"].as_i64().unwrap();
    store
        .set_config("worker_cid-spike_activity", "true")
        .unwrap();

    let mut rx: i64 = 0;
    // 72 baseline hours: 10 MiB/hour each (1 heartbeat per hour at :30, age = 3600s <= MAX_BASELINE_AGE_SECONDS)
    for h in 0..72 {
        let t = spike_start + chrono::Duration::hours(h) + chrono::Duration::minutes(30);
        rx += 10 * 1024 * 1024;
        let (st, _) = send_heartbeat(
            &store,
            t,
            json!({
                "name": "spike-box",
                "client_id": "cid-spike",
                "system_info": {"os": "linux", "containers_listed": true},
                "containers": [{
                    "slug": "earnapp",
                    "name": "cashpilot-earnapp",
                    "container_id": "c-spike-1",
                    "status": "running",
                    "net_rx_bytes": rx,
                    "net_tx_bytes": 1000,
                }]
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    // Hour 72: 2 GiB spike (> 1 GiB floor and > 10 * 10 MiB median)
    let spike_hour_t = spike_start + chrono::Duration::hours(72) + chrono::Duration::minutes(30);
    rx += 2 * 1024 * 1024 * 1024;
    let (st, _) = send_heartbeat(
        &store,
        spike_hour_t,
        json!({
            "name": "spike-box",
            "client_id": "cid-spike",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "earnapp",
                "name": "cashpilot-earnapp",
                "container_id": "c-spike-1",
                "status": "running",
                "net_rx_bytes": rx,
                "net_tx_bytes": 1000,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let spike_check_now = spike_start + chrono::Duration::hours(73) + chrono::Duration::minutes(5);
    run_activity_hourly_at(&jobs, spike_check_now, None).await;

    let spike_alerts: Vec<(String, String)> = store
        .with_connection(|conn| {
            let mut stmt =
                conn.prepare("SELECT subject, message FROM alerts WHERE kind = 'activity_spike'")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap();
    assert_eq!(
        spike_alerts.len(),
        1,
        "expected 1 activity_spike alert from heartbeat usage rows, got: {spike_alerts:?}"
    );
    assert_eq!(spike_alerts[0].0, "cid-spike:cashpilot-earnapp:bytes");
}

#[tokio::test]
async fn heartbeat_usage_edge_cases_and_concurrency() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 14, 0, 0).unwrap();

    // Missing counters, stopped container, stale baseline (> 3600s), bool/negative cpu/mem
    let (st, body) = send_heartbeat(
        &store,
        t0,
        json!({
            "name": "edge-box",
            "client_id": "cid-edge",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [
                {
                    "slug": "earnapp",
                    "name": "host-net",
                    "container_id": "h1",
                    "status": "running",
                    "cpu_percent": true,
                    "memory_mb": -5.0,
                    "net_rx_bytes": null,
                    "net_tx_bytes": null,
                },
                {
                    "slug": "earnapp",
                    "name": "stopped-one",
                    "container_id": "s1",
                    "status": "exited",
                    "cpu_percent": 10.0,
                    "memory_mb": 20.0,
                    "net_rx_bytes": 100,
                    "net_tx_bytes": 100,
                },
                {
                    "slug": "honeygain",
                    "name": "stale-one",
                    "container_id": "st1",
                    "status": "RUNNING",
                    "cpu_percent": 5.0,
                    "memory_mb": 50.0,
                    "net_rx_bytes": 1000,
                    "net_tx_bytes": 2000,
                }
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wid = body["worker_id"].as_i64().unwrap();

    // 3601 seconds later -> stale baseline -> traffic_lost = 1, rx/tx NULL
    let t_stale = t0 + chrono::Duration::seconds(3601);
    let (st, _) = send_heartbeat(
        &store,
        t_stale,
        json!({
            "name": "edge-box",
            "client_id": "cid-edge",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "honeygain",
                "name": "stale-one",
                "container_id": "st1",
                "status": "running",
                "cpu_percent": 6.0,
                "memory_mb": 55.0,
                "net_rx_bytes": 999999,
                "net_tx_bytes": 999999,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let rows = read_hourly(&store);
    // stopped-one is absent; host-net has no_counters=1 and cpu_n=0, mem_n=0
    assert!(!rows.iter().any(|r| r.container == "stopped-one"));
    let host = rows.iter().find(|r| r.container == "host-net").unwrap();
    assert_eq!(host.no_counters, 1);
    assert_eq!(host.cpu_n, 0);
    assert_eq!(host.mem_n, 0);
    assert_eq!(host.rx_bytes, None);

    let stale = rows
        .iter()
        .find(|r| r.container == "stale-one" && r.hour == t0.timestamp() + 3600)
        .unwrap();
    assert_eq!(stale.traffic_lost, 1);
    assert_eq!(stale.rx_bytes, None);
    assert_eq!(stale.tx_bytes, None);

    // Two concurrent heartbeats at the exact same timestamp count traffic delta at most once.
    let t_conc = t_stale + chrono::Duration::seconds(60);
    let payload = json!({
        "name": "edge-box",
        "client_id": "cid-edge",
        "system_info": {"os": "linux", "containers_listed": true},
        "containers": [{
            "slug": "honeygain",
            "name": "stale-one",
            "container_id": "st1",
            "status": "running",
            "cpu_percent": 7.0,
            "memory_mb": 60.0,
            "net_rx_bytes": 1_000_500,
            "net_tx_bytes": 1_000_600,
        }]
    });
    let (r1, r2) = tokio::join!(
        send_heartbeat(&store, t_conc, payload.clone()),
        send_heartbeat(&store, t_conc, payload),
    );
    assert_eq!(r1.0, StatusCode::OK);
    assert_eq!(r2.0, StatusCode::OK);

    let rows = read_hourly(&store);
    let conc_row = rows
        .iter()
        .find(|r| r.container == "stale-one" && r.hour == t0.timestamp() + 3600)
        .unwrap();
    // Delta from 999999 to 1_000_500 is 501; must NOT be 1002!
    assert_eq!(conc_row.rx_bytes, Some(501));
    assert_eq!(conc_row.tx_bytes, Some(601));
    assert_eq!(conc_row.net_seconds, 60.0);
    let counters = read_counters(&store);
    assert!(
        counters
            .iter()
            .any(|c| c.0 == wid && c.1 == "st1" && c.2 == 1_000_500)
    );
}

#[tokio::test]
async fn large_counters_stay_integer_and_usage_readers_accept_real_rows() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 15, 0, 0).unwrap();

    // Two containers with the same name ("x"), each rising by 9e18 bytes in the same hour,
    // plus a second distinct container ("y") rising by 9e18 so the page sum across containers
    // also stays within i64::MAX.
    let big = 9_000_000_000_000_000_000i64;
    for (step, (name, cid, val)) in [
        ("x", "a", 0i64),
        ("x", "a", big),
        ("x", "b", 0i64),
        ("x", "b", big),
        ("y", "c", 0i64),
        ("y", "c", big),
    ]
    .into_iter()
    .enumerate()
    {
        let (st, _) = send_heartbeat(
            &store,
            t0 + chrono::Duration::seconds(step as i64 + 1),
            json!({
                "name": "large-counter-box",
                "client_id": "cid-large-counter",
                "system_info": {"os": "linux", "containers_listed": true},
                "containers": [{
                    "slug": "honeygain",
                    "name": name,
                    "container_id": cid,
                    "status": "running",
                    "net_rx_bytes": val,
                    "net_tx_bytes": val,
                }]
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let (rx_type, tx_type, rx_val): (String, String, i64) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT typeof(rx_bytes), typeof(tx_bytes), rx_bytes FROM usage_hourly WHERE container = 'x'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(rx_type, "integer", "capped sum must stay INTEGER");
    assert_eq!(tx_type, "integer", "capped sum must stay INTEGER");
    assert_eq!(rx_val, i64::MAX);

    let (st, body) = get_usage(&store, t0 + chrono::Duration::minutes(5), 7).await;
    assert_eq!(
        st,
        StatusCode::OK,
        "/api/usage must return 200 after large counter sums: {body}"
    );
    let rx_series = body["series"]["rx_bytes"].as_array().unwrap();
    assert!(
        rx_series.iter().any(|v| v.as_i64() == Some(i64::MAX)),
        "multi-container hourly total must saturate at i64::MAX, got: {rx_series:?}"
    );
    assert!(
        store.get_usage_hourly_since(0).is_ok(),
        "get_usage_hourly_since must succeed"
    );

    // Also prove both readers accept a pre-existing REAL row (from older or 3.x databases).
    let wid: i64 = store
        .with_connection(|c| c.query_row("SELECT id FROM workers LIMIT 1", [], |r| r.get(0)))
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO usage_hourly \
                 (worker_id, container, hour, slug, beats, rx_bytes, tx_bytes, net_seconds) \
                 VALUES (?1, 'legacy-real', ?2, 'honeygain', 2, 1.8e19, 1.8e19, 120.0)",
                rusqlite::params![wid, t0.timestamp()],
            )
        })
        .unwrap();
    let (st2, body2) = get_usage(&store, t0 + chrono::Duration::minutes(5), 7).await;
    assert_eq!(
        st2,
        StatusCode::OK,
        "/api/usage must return 200 with a stored REAL row: {body2}"
    );
    let since_rows = store
        .get_usage_hourly_since(0)
        .expect("REAL-tolerant since");
    assert!(
        since_rows
            .iter()
            .any(|r| r.container == "legacy-real" && r.tx_bytes == Some(i64::MAX))
    );
    let bytes_rows = store
        .get_usage_hourly_bytes_for_worker(0, wid)
        .expect("REAL-tolerant bytes_for_worker");
    assert!(
        bytes_rows
            .iter()
            .any(|r| r.container == "legacy-real" && r.rx_bytes == Some(i64::MAX))
    );
}

#[tokio::test]
async fn usage_baselines_are_isolated_per_worker_and_accept_boolean_counters() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 16, 0, 0).unwrap();

    // Worker 1 establishes baseline for container_id "shared-cid" at rx=1000, tx=2000,
    // and reports a container with boolean network counters (treated as 1 and 0, matching 3.x).
    let (st, b1) = send_heartbeat(
        &store,
        t0,
        json!({
            "name": "w1",
            "client_id": "cid-worker-1",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [
                {
                    "slug": "honeygain",
                    "name": "cashpilot-honeygain",
                    "container_id": "shared-cid",
                    "status": "running",
                    "net_rx_bytes": 1000,
                    "net_tx_bytes": 2000,
                },
                {
                    "slug": "earnapp",
                    "name": "bool-counter",
                    "container_id": "bool-cid",
                    "status": "running",
                    "net_rx_bytes": true,
                    "net_tx_bytes": false,
                }
            ]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let w1 = b1["worker_id"].as_i64().unwrap();

    // Worker 2 reports the same container_id "shared-cid" for the first time at rx=5000, tx=6000.
    // Must be treated as first sight for worker 2 (NULL delta), not 5000-1000=4000.
    let (st, b2) = send_heartbeat(
        &store,
        t0 + chrono::Duration::seconds(60),
        json!({
            "name": "w2",
            "client_id": "cid-worker-2",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [{
                "slug": "honeygain",
                "name": "cashpilot-honeygain",
                "container_id": "shared-cid",
                "status": "running",
                "net_rx_bytes": 5000,
                "net_tx_bytes": 6000,
            }]
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let w2 = b2["worker_id"].as_i64().unwrap();
    assert_ne!(w1, w2);

    let rows = read_hourly(&store);
    let r2 = rows.iter().find(|r| r.worker_id == w2).unwrap();
    assert_eq!(
        r2.rx_bytes, None,
        "worker 2 must not inherit worker 1's baseline for the same container_id"
    );
    assert_eq!(r2.tx_bytes, None);

    let bool_row = rows.iter().find(|r| r.container == "bool-counter").unwrap();
    assert_eq!(
        bool_row.no_counters, 0,
        "boolean network counters must be recorded as numeric 1/0, not unknown"
    );
    let counters = read_counters(&store);
    assert!(
        counters
            .iter()
            .any(|c| c.0 == w1 && c.1 == "bool-cid" && c.2 == 1 && c.3 == 0),
        "boolean counters must store (1, 0) baseline in usage_counters: {counters:?}"
    );
}

/// A service in a restart loop has no address when it is read, so Docker gives no counters.
/// Only the container that is on the host network may be called that.
#[tokio::test]
async fn a_restarting_container_is_not_reported_on_the_host_network() {
    let (_dir, store) = test_store();
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 10, 0, 0).unwrap();
    let container = |name: &str, network: Option<&str>| {
        json!({
            "slug": "honeygain", "name": name, "container_id": name, "status": "running",
            "cpu_percent": 1.0, "memory_mb": 10.0, "net_rx_bytes": null, "net_tx_bytes": null,
            "network": network,
        })
    };
    let (st, body) = send_heartbeat(
        &store,
        now,
        json!({
            "name": "box-a", "client_id": "cid-a",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [
                container("looping", Some("cashpilot-isolated")),
                container("on-host", Some("host")),
                container("in-tunnel", Some("container:abc")),
                container("old-worker", None),
            ],
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, usage) = get_usage(&store, now, 1).await;
    assert_eq!(st, StatusCode::OK, "{usage}");
    let listed = usage["servers"][0]["containers"].as_array().unwrap();
    assert_eq!(listed.len(), 4, "{usage}");
    for c in listed {
        assert_eq!(c["no_counters"], true, "{c}");
        assert_eq!(c["not_running"], c["name"] == "looping", "{c}");
    }
}
