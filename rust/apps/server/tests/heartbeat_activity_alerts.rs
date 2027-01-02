//! End-to-end tests for `activity_mail` and `activity_lan` alerts raised on heartbeat.

use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const FLEET_KEY: &str = "fixture-fleet-key-activity-test";
const ADMIN_KEY: &str = "fixture-admin-key-activity-test";
const READONLY_KEY: &str = "fixture-readonly-key-activity-test";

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
        secret_key: Secret::new("fixture-secret-key-activity-test"),
        bearer: BearerKeys {
            fleet: Some(Secret::new(FLEET_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            readonly: Some(Secret::new(READONLY_KEY)),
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

async fn get_bell(store: &Arc<ServerStore>, now: DateTime<Utc>, key: &str) -> (StatusCode, Value) {
    let routers = router_at(store.clone(), now);
    let req = Request::builder()
        .method("GET")
        .uri("/api/collector-alerts")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .body(Body::empty())
        .unwrap();
    let resp = routers.ui.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

fn stored_alerts(store: &ServerStore) -> Vec<(String, String, String)> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare("SELECT kind, subject, message FROM alerts ORDER BY id")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
}

#[tokio::test]
async fn heartbeat_activity_raises_mail_and_lan_alerts_bell_and_cooldowns() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
    let window_end = t0.timestamp();

    // Register a 3.x-style worker (no client_id, name used as cid) and enable Activity
    let (st, _) = send_heartbeat(
        &store,
        t0,
        json!({
            "name": "legacy-3x-box",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    store
        .set_config("worker_legacy-3x-box_activity", "true")
        .unwrap();

    // Send an Activity window with:
    // - outbound TCP public port 25 and 587 (mail)
    // - outbound TCP lan port 22 with syn_sent=2 (pending)
    // - outbound TCP metadata port 80
    // - outbound TCP infra/peer (must NOT alert)
    let window = json!({
        "v": 1,
        "window_end": window_end,
        "worker_status": "ok",
        "leftover_probes": [],
        "samples": [{
            "container": "cashpilot-honeygain",
            "status": "ok",
            "reason": "",
            "members": [],
            "network_mode": "bridge",
            "truncated": false,
            "opens": 10,
            "out": [
                ["tcp", "203.0.113.10", 25, "public", 1, {"closed": 1}],
                ["tcp", "203.0.113.11", 587, "public", 1, {"est": 1}],
                ["tcp", "192.168.1.5", 22, "lan", 1, {"syn_sent": 2}],
                ["tcp", "169.254.169.254", 80, "metadata", 1, {"est": 1}],
                ["tcp", "10.0.0.1", 53, "infra", 1, {"est": 1}],
                ["tcp", "172.17.0.3", 8080, "peer", 1, {"est": 1}]
            ],
            "in": []
        }]
    });

    let (st, body) = send_heartbeat(
        &store,
        t0,
        json!({
            "name": "legacy-3x-box",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [],
            "activity": window.clone()
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["activity"]["stored"], json!(true));

    let alerts = stored_alerts(&store);
    assert_eq!(
        alerts.len(),
        3,
        "expected mail + lan + metadata alerts, got: {alerts:?}"
    );
    // 1. activity_mail
    let mail = alerts
        .iter()
        .find(|a| a.0 == "activity_mail")
        .expect("activity_mail alert");
    assert_eq!(mail.1, "legacy-3x-box:cashpilot-honeygain");
    assert!(mail.2.starts_with("On legacy-3x-box: "), "{}", mail.2);
    assert!(mail.2.contains("25, 587"), "{}", mail.2);
    assert!(
        !mail.2.contains("203.0.113"),
        "must not leak IP: {}",
        mail.2
    );

    // 2. activity_lan (lan with pending)
    let lan = alerts
        .iter()
        .find(|a| a.0 == "activity_lan" && a.1.ends_with(":lan"))
        .expect("activity_lan :lan alert");
    assert_eq!(lan.1, "legacy-3x-box:cashpilot-honeygain:lan");
    assert!(lan.2.contains("your local network"), "{}", lan.2);
    assert!(lan.2.contains("still pending"), "{}", lan.2);
    assert!(
        !lan.2.contains("192.168.1.5"),
        "must not leak IP: {}",
        lan.2
    );

    // 3. activity_lan (metadata)
    let meta = alerts
        .iter()
        .find(|a| a.0 == "activity_lan" && a.1.ends_with(":metadata"))
        .expect("activity_lan :metadata alert");
    assert_eq!(meta.1, "legacy-3x-box:cashpilot-honeygain:metadata");
    assert!(meta.2.contains("cloud metadata"), "{}", meta.2);
    assert!(
        !meta.2.contains("169.254.169.254"),
        "must not leak IP: {}",
        meta.2
    );

    // Owner sees activity_* in GET /api/collector-alerts; readonly does NOT.
    let (st, owner_bell) = get_bell(&store, t0, ADMIN_KEY).await;
    assert_eq!(st, StatusCode::OK);
    let owner_alerts = owner_bell["alerts"].as_array().unwrap();
    assert_eq!(
        owner_alerts
            .iter()
            .filter(|a| a["kind"].as_str().unwrap_or("").starts_with("activity_"))
            .count(),
        3
    );
    let (st, _ro_bell) = get_bell(&store, t0, READONLY_KEY).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Duplicate window -> still 3 rows
    let (st, _) = send_heartbeat(
        &store,
        t0 + chrono::Duration::seconds(30),
        json!({
            "name": "legacy-3x-box",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [],
            "activity": window
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stored_alerts(&store).len(), 3);

    // New window 7 hours later: LAN cooldown (6h) elapsed -> 2 new LAN rows; Mail cooldown (24h) NOT elapsed -> no new mail row.
    let t_7h = t0 + chrono::Duration::hours(7);
    let mut window_7h = window;
    window_7h["window_end"] = json!(t_7h.timestamp());
    let (st, _) = send_heartbeat(
        &store,
        t_7h,
        json!({
            "name": "legacy-3x-box",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [],
            "activity": window_7h
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let alerts_7h = stored_alerts(&store);
    assert_eq!(
        alerts_7h.len(),
        5,
        "expected 2 new LAN alerts after 7h (mail still in 24h cooldown), got: {alerts_7h:?}"
    );

    // 25 hours after t_7h: bell clears expired activity alerts (> 24h old)
    let t_expired = t_7h + chrono::Duration::hours(25);
    let (st, expired_bell) = get_bell(&store, t_expired, ADMIN_KEY).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        expired_bell["alerts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["kind"].as_str().unwrap_or("").starts_with("activity_"))
            .count(),
        0
    );
}

#[tokio::test]
async fn duplicate_activity_window_does_not_re_raise_alert_when_written_is_zero() {
    let (_dir, store) = test_store();
    let t0 = Utc.with_ymd_and_hms(2026, 6, 1, 16, 0, 0).unwrap();

    // Register worker and enable activity.
    let (st, _) = send_heartbeat(
        &store,
        t0,
        json!({
            "name": "dup-window-box",
            "client_id": "cid-dup-window",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": []
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    store
        .set_config("worker_cid-dup-window_activity", "true")
        .unwrap();

    let window = json!({
        "v": 1,
        "window_end": t0.timestamp(),
        "worker_status": "ok",
        "leftover_probes": [],
        "samples": [{
            "container": "cashpilot-honeygain",
            "status": "ok",
            "reason": "",
            "members": [],
            "network_mode": "bridge",
            "truncated": false,
            "opens": 2,
            "out": [
                ["tcp", "198.51.100.25", 587, "public", 2, {"est": 2}]
            ],
            "in": []
        }]
    });

    // First send writes the window and raises 1 activity_mail alert.
    let (st, _) = send_heartbeat(
        &store,
        t0,
        json!({
            "name": "dup-window-box",
            "client_id": "cid-dup-window",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [],
            "activity": window
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stored_alerts(&store).len(), 1);

    // Clear the alert row so cooldown cannot mask a duplicate-window alert.
    store
        .with_connection(|c| c.execute("DELETE FROM alerts", []))
        .unwrap();
    assert!(stored_alerts(&store).is_empty());

    // Re-send the exact same window (same window_end -> written == 0): must not raise an alert.
    let (st, _) = send_heartbeat(
        &store,
        t0 + chrono::Duration::seconds(10),
        json!({
            "name": "dup-window-box",
            "client_id": "cid-dup-window",
            "system_info": {"os": "linux", "containers_listed": true},
            "containers": [],
            "activity": window
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        stored_alerts(&store).is_empty(),
        "duplicate activity window with written == 0 must not raise an alert"
    );
}

#[tokio::test]
async fn host_cgroup_readings_raise_mail_and_lan_alerts() {
    let (_dir, store) = test_store();
    let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();
    let mut report = json!({
        "name":"host-box", "client_id":"host-cid",
        "system_info":{"os":"linux","containers_listed":true},
        "containers":[]
    });
    let (status, _) = send_heartbeat(&store, now, report.clone()).await;
    assert_eq!(status, StatusCode::OK);
    store
        .set_config("worker_host-cid_activity", "true")
        .unwrap();
    report["activity"] = json!({
        "v":1, "window_end":now.timestamp(), "worker_status":"ok", "leftover_probes":[],
        "samples":[{
            "container":"cashpilot-honeygain", "members":["cashpilot-honeygain"],
            "network_mode":"host", "status":"ok", "reason":"host_cgroup", "truncated":false,
            "opens":null, "in":[],
            "out":[
                ["tcp","203.0.113.10",25,"public",1,{"est":1}],
                ["tcp","192.168.1.5",22,"lan",1,{"syn_sent":2}]
            ]
        }]
    });
    let (status, body) = send_heartbeat(&store, now, report).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["activity"]["stored"], true);
    let mut kinds: Vec<_> = stored_alerts(&store)
        .into_iter()
        .map(|(kind, _, _)| kind)
        .collect();
    kinds.sort_unstable();
    assert_eq!(kinds, ["activity_lan", "activity_mail"]);
}
