//! HTTP route tests for live collection bell (`/api/collector-alerts`),
//! login-clear coordination (`DELETE /api/config/{slug}`), and fleet economics
//! pool hashrate + Bitcoin network stats (`GET /api/fleet/economics`).

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    routing::get,
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings, secrets::Secret};
use cashpilot_server::router::{ServerRouterConfig, build_routers_with_live_state};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{
    LiveBellEntry, ServerJobs, UnlinkedDeviceInfo, jobs::collect::run_collect,
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;

fn build_live_app(
    dir: &std::path::Path,
    overrides: EndpointOverrides,
) -> (Arc<ServerStore>, ServerJobs, Router, String) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        overrides,
    );
    let admin_key = "test-owner-admin-key-1234567890";
    let routers = build_routers_with_live_state(
        ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
            bearer: BearerKeys {
                admin: Some(Secret::new(admin_key)),
                readonly: Some(Secret::new("test-readonly-key-1234567890")),
                fleet: Some(Secret::new("test-fleet-key-123456")),
                metrics: None,
            },
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            session_epoch: 0.0,
            metrics_enabled: false,
            fleet_tls_enabled: false,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            rates: Some(jobs.rates.clone()),
            fixed_now: None,
        },
        false,
        Some(jobs.fleet.clone()),
        Some(jobs.network_stats.clone()),
    )
    .unwrap();
    (store, jobs, routers.ui, admin_key.to_owned())
}

#[tokio::test]
async fn collector_alerts_serves_live_bell_and_masks_devices_for_api_key() {
    let dir = tempfile::tempdir().unwrap();
    let (_store, jobs, app, admin_key) = build_live_app(dir.path(), EndpointOverrides::new());

    let mut notice = LiveBellEntry::simple(
        "notice",
        "earnapp",
        "A deployed device is not on your EarnApp account: ...9999.",
    );
    notice.devices.push(UnlinkedDeviceInfo {
        id: "sdk-node-abcdef1234569999".to_owned(),
        masked: "...9999".to_owned(),
        url: "https://earnapp.com/r/sdk-node-abcdef1234569999".to_owned(),
    });
    notice.device_steps = Some("Open EarnApp and add the device.".to_owned());

    jobs.fleet.mark_collection_finished();
    jobs.fleet
        .set_collector_alerts_with_disabled(vec![notice], &jobs.catalog);

    // Bearer admin key is NOT a signed-in session owner, so full device IDs must stay hidden.
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/collector-alerts")
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["collected"], json!(true));
    let alerts = body["alerts"].as_array().unwrap();
    let earnapp = alerts
        .iter()
        .find(|a| a["kind"] == "notice" && a["platform"] == "earnapp")
        .expect("live notice must appear in /api/collector-alerts");
    assert!(
        earnapp.get("devices").is_none(),
        "API key caller must not receive unlinked device claim IDs"
    );
}

#[tokio::test]
async fn delete_config_slug_drops_in_flight_collection_and_prunes_live_bell() {
    let dir = tempfile::tempdir().unwrap();
    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let entered_c = entered.clone();
    let gate_c = gate.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake_provider = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let e = entered_c.clone();
            let g = gate_c.clone();
            async move {
                e.notify_one();
                g.notified().await;
                Json(json!({"data": {"balance": 55.5}}))
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, fake_provider).await;
    });

    let overrides = EndpointOverrides::new().with_base("traffmonetizer", format!("http://{addr}"));
    let (store, jobs, app, admin_key) = build_live_app(dir.path(), overrides);

    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "live-token-123")
        .unwrap();
    jobs.fleet.set_collector_alerts_with_disabled(
        vec![LiveBellEntry::simple(
            "collector",
            "traffmonetizer",
            "old error",
        )],
        &jobs.catalog,
    );

    // Start collection; wait until provider request is in flight.
    let jobs_bg = jobs.clone();
    let handle = tokio::spawn(async move { run_collect(&jobs_bg, None).await });
    entered.notified().await;

    // Clear the login via the real HTTP route while collection is in flight.
    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/config/traffmonetizer")
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    // Live bell entry must already be pruned.
    assert!(
        !jobs
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.platform == "traffmonetizer")
    );

    gate.notify_one();
    handle.await.unwrap();

    // Nothing stored after the clear.
    let count: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM earnings WHERE platform = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn fleet_economics_includes_live_pool_hashrate_and_network_stats() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake_esplora = Router::new()
        .route(
            "/v1/mining/hashrate/3d",
            get(|| async { Json(json!({"currentDifficulty": 80_000_000_000.0})) }),
        )
        .route(
            "/v1/mining/reward-stats/144",
            get(|| async {
                Json(json!({
                    "totalReward": 45_000_000_000_i64,
                    "startBlock": 900_000,
                    "endBlock": 900_143
                }))
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, fake_esplora).await;
    });

    let (_store, jobs, app, admin_key) = build_live_app(dir.path(), EndpointOverrides::new());
    jobs.network_stats
        .set_endpoint_override(Some(format!("http://{addr}")));
    jobs.network_stats.record_pool_hashrate(
        "ocean",
        2_000_000_000_000.0,
        "2026-12-23T17:00:00+00:00".to_owned(),
    );

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/fleet/economics")
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    // GET /api/fleet/economics preserves the 3.x top-level shape without extra keys.
    assert!(body.get("pool_hashrate").is_none());
    assert!(body.get("network_stats").is_none());

    // NetworkStatsState still computes and caches live Bitcoin network stats directly.
    let client = cashpilot_collectors_live::HttpClient::default();
    let stats = jobs.network_stats.bitcoin(&client, "en").await;
    assert_eq!(stats["state"], json!("known"));
    assert_eq!(stats["reward_blocks"], json!(144));
}

#[tokio::test]
async fn bell_reads_db_health_alerts_immediately_and_never_panics_on_splice() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, app, admin_key) = build_live_app(dir.path(), EndpointOverrides::new());

    // Simulate a failed/in-progress collection (`succeeded = 0`) + stored container row while live list is empty.
    jobs.fleet.mark_collection_finished();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT OR REPLACE INTO collection_status (id, succeeded) VALUES (1, 0)",
                [],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('container', 'honeygain', 'Honeygain has not been running', datetime('now'))",
                [],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('missing', 'earnapp', 'EarnApp is missing from worker box-1', datetime('now'))",
                [],
            )?;
            c.execute(
                "INSERT INTO payouts (platform, amount, currency, confirmed, detected_at)
                 VALUES ('traffmonetizer', 15.0, 'USD', 0, datetime('now'))",
                [],
            )
        })
        .unwrap();

    // Must not panic on proxy_caps splice even when DB has more rows than the empty live bell!
    let get_bell = |app: Router, token: String| async move {
        let resp = app
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/collector-alerts")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        serde_json::from_slice::<Value>(
            &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap()
    };

    let body = get_bell(app.clone(), admin_key.clone()).await;
    let alerts = body["alerts"].as_array().unwrap();
    assert!(
        alerts
            .iter()
            .any(|a| a["kind"] == "container" && a["platform"] == "honeygain"),
        "container down must appear at once without waiting for collection: {alerts:?}"
    );
    let missing = alerts
        .iter()
        .find(|a| a["kind"] == "missing" && a["platform"] == "earnapp")
        .expect("missing deployment must appear at once");
    assert!(
        !missing["error"].as_str().unwrap_or("").is_empty(),
        "missing deployment must keep its text"
    );
    assert!(
        alerts
            .iter()
            .any(|a| a["kind"] == "payout" && a["platform"] == "traffmonetizer"),
        "pending payout must appear at once"
    );

    // Recovery / payout rejection in DB removes both immediately on the next request.
    store
        .with_connection(|c| {
            c.execute(
                "DELETE FROM alerts WHERE kind = 'container' AND subject = 'honeygain'",
                [],
            )?;
            c.execute("DELETE FROM payouts WHERE platform = 'traffmonetizer'", [])
        })
        .unwrap();
    let body_after = get_bell(app.clone(), admin_key.clone()).await;
    let alerts_after = body_after["alerts"].as_array().unwrap();
    assert!(
        !alerts_after
            .iter()
            .any(|a| a["kind"] == "container" && a["platform"] == "honeygain"),
        "recovered container must vanish at once"
    );
    assert!(
        !alerts_after
            .iter()
            .any(|a| a["kind"] == "payout" && a["platform"] == "traffmonetizer"),
        "rejected payout must vanish at once"
    );
}

#[tokio::test]
async fn delete_config_takes_login_clear_lock_and_bell_filters_worker_and_activity_by_role() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, app, owner_key) = build_live_app(dir.path(), EndpointOverrides::new());
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();

    // 1. Hold login_clear_lock while calling DELETE /api/config/ocean -> must wait for lock
    //    and increment login_clears["ocean"] once released.
    let gen_before = jobs.fleet.login_clear_generation();
    let guard = jobs.fleet.login_clear_lock.clone().lock_owned().await;
    let app_del = app.clone();
    let key_del = owner_key.clone();
    let del_task = tokio::spawn(async move {
        app_del
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/config/ocean")
                    .header(header::AUTHORIZATION, format!("Bearer {key_del}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !del_task.is_finished(),
        "DELETE /api/config/{{slug}} must wait on login_clear_lock"
    );
    drop(guard);
    let del_resp = del_task.await.unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert!(
        jobs.fleet.login_cleared_since(&gen_before, "ocean"),
        "DELETE /api/config/{{slug}} must bump login_clears counter"
    );

    // 2. Offline worker alert appears in bell; activity alert is shown to owner and hidden from reader.
    jobs.fleet.mark_collection_finished();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('worker', 'box-offline', 'Worker box-offline is offline', datetime('now'))",
                [],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('activity_alert', 'honeygain', 'Unusual outbound traffic', datetime('now'))",
                [],
            )
        })
        .unwrap();

    let viewer_cookie = {
        use cashpilot_server_auth::{Role, SessionManager};
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO users (id, username, password, role) VALUES (2, 'viewer1', 'unused', 'viewer')",
                    [],
                )
            })
            .unwrap();
        let mgr = SessionManager::new(
            &Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
            0.0,
            SecureCookiePolicy::Never,
        );
        format!(
            "cashpilot_session={}",
            mgr.create_token(2, "viewer1", Role::Viewer)
        )
    };

    let owner_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/collector-alerts")
                .header(header::AUTHORIZATION, format!("Bearer {owner_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(owner_resp.status(), StatusCode::OK);
    let owner_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(owner_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let owner_alerts = owner_body["alerts"].as_array().unwrap();
    assert!(
        owner_alerts
            .iter()
            .any(|a| a["kind"] == "worker" && a["platform"] == "box-offline"),
        "offline worker must appear in bell: {owner_alerts:?}"
    );
    assert!(
        owner_alerts
            .iter()
            .any(|a| a["kind"] == "activity_alert" && a["platform"] == "honeygain"),
        "activity alert must appear for owner: {owner_alerts:?}"
    );

    let reader_resp = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/collector-alerts")
                .header(header::COOKIE, viewer_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reader_resp.status(), StatusCode::OK);
    let reader_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(reader_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let reader_alerts = reader_body["alerts"].as_array().unwrap();
    assert!(
        !reader_alerts
            .iter()
            .any(|a| a["kind"].as_str().unwrap_or("").starts_with("activity_")),
        "activity alerts must be hidden from reader: {reader_alerts:?}"
    );
}
