//! HTTP route tests for live collection bell (`/api/collector-alerts`),
//! login-clear coordination (`DELETE /api/config/{slug}`), and fleet economics
//! pool hashrate + Bitcoin network stats (`GET /api/fleet/economics`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings, secrets::Secret};
use cashpilot_pricing::Rates;
use cashpilot_server::router::{ServerRouterConfig, build_routers_with_live_state};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{
    LiveBellEntry, LiveRates, ServerJobs, UnlinkedDeviceInfo, jobs::collect::run_collect,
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
    build_live_app_with_rates(dir, overrides, None)
}

fn build_live_app_with_rates(
    dir: &std::path::Path,
    overrides: EndpointOverrides,
    rates: Option<LiveRates>,
) -> (Arc<ServerStore>, ServerJobs, Router, String) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let mut jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        overrides,
    );
    if let Some(rates) = rates {
        jobs.rates = rates;
    }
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
            metrics_enabled: true,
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

/// A pool and a bitcoin explorer with the answers recorded for 3.x
/// (`tests/test_expected_earnings.py`): 1.2 TH/s then earned 0.00001688 BTC in 30 days.
#[tokio::test]
async fn a_bitcoin_pool_shows_its_expected_bitcoin() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const READ_AT: &str = "2026-11-26T10:00:00+00:00";
    let dir = tempfile::tempdir().unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let down = Arc::new(AtomicBool::new(false));
    let (count, fail) = (asked.clone(), down.clone());
    let explorer = Router::new()
        .route(
            "/v1/mining/hashrate/3d",
            get(move || {
                count.fetch_add(1, Ordering::SeqCst);
                let down = fail.load(Ordering::SeqCst);
                async move {
                    if down {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    Json(json!({"currentDifficulty": 134_823_837_323_272.7})).into_response()
                }
            }),
        )
        .route(
            "/v1/mining/reward-stats/144",
            get(|| async {
                Json(json!({
                    "totalReward": "45263587901",
                    "startBlock": 977_385,
                    "endBlock": 977_528
                }))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, explorer).await;
    });

    let rates = LiveRates::from_rates(Rates {
        fiat: BTreeMap::new(),
        crypto_usd: BTreeMap::from([("BTC".to_owned(), 90_000.0)]),
    });
    let (store, jobs, app, admin_key) =
        build_live_app_with_rates(dir.path(), EndpointOverrides::new(), Some(rates));
    jobs.network_stats
        .set_endpoint_override(Some(format!("http://{addr}")));
    store.save_deployment("ocean", "", "external").unwrap();
    store
        .save_deployment("2miners-etc", "", "external")
        .unwrap();
    store
        .with_connection(|c| {
            for (days_ago, balance) in [(3, 0.001), (1, 0.002), (0, 0.003)] {
                c.execute(
                    "INSERT INTO earnings (platform, date, balance, currency, fx_rate_usd, source, account_id)
                     VALUES ('ocean', date('now', ?1), ?2, 'BTC', 90000.0, 'server', '')",
                    rusqlite::params![format!("-{days_ago} days"), balance],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    let row = async |slug: &str| {
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/fleet/economics")
                    .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        // The two inputs are not part of the answer.
        assert!(body.get("pool_hashrate").is_none());
        assert!(body.get("network_stats").is_none());
        body["machines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["slug"] == slug)
            .unwrap_or_else(|| panic!("no row for {slug}: {body}"))
            .clone()
    };

    // No hashrate, or only one of a pool that pays another coin: nothing to expect, and the
    // explorer is not asked.
    assert!(row("ocean").await["expected"].is_null());
    jobs.network_stats
        .record_pool_hashrate("2miners-etc", 1.2e12, READ_AT.to_owned());
    assert!(row("2miners-etc").await["expected"].is_null());
    assert_eq!(asked.load(Ordering::SeqCst), 0);

    // Both inputs. A second page load uses the stored network figures.
    jobs.network_stats
        .record_pool_hashrate("ocean", 1.2e12, READ_AT.to_owned());
    for _ in 0..2 {
        let ocean = row("ocean").await;
        assert_eq!(
            ocean["expected"],
            json!({
                "estimate": true,
                "state": "known",
                "source": "127.0.0.1",
                "currency": "BTC",
                "hashrate_hs": 1.2e12,
                "measured_at": READ_AT,
                "monthly_coin": 0.00001688,
                "monthly_usd": 1.5196,
                "credited_days": 3,
                "credited_days_coin": 0.00000169,
                "credited_days_usd": 0.152,
            })
        );
        // The credit itself stays what the pool credited.
        let credited = ocean["monthly_gross"].as_f64().unwrap();
        assert!((credited - 180.0).abs() < 1e-6, "{ocean}");
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    // The stored network figures are over and the explorer does not answer: no old figure.
    jobs.network_stats.reset_state();
    down.store(true, Ordering::SeqCst);
    let expected = row("ocean").await["expected"].clone();
    assert_eq!(expected["state"], "unreachable");
    assert_eq!(expected["hashrate_hs"], 1.2e12);
    assert!(expected["detail"].is_string(), "{expected}");
    assert!(expected.get("monthly_coin").is_none(), "{expected}");

    // A failed collection removes the old hashrate, and the estimate with it.
    jobs.network_stats.clear_pool_hashrate("ocean");
    assert!(row("ocean").await["expected"].is_null());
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

#[tokio::test]
async fn scheduler_bell_omits_false_collection_failure_and_restores_real_ones() {
    use cashpilot_scheduler::{Config as SchedulerConfig, Job};
    use cashpilot_scheduler_runtime::{driver_with_steps, system_clock};
    use cashpilot_server_jobs::ServerStoreStamps;
    use std::num::NonZeroU32;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let hold_request = Arc::new(AtomicBool::new(true));
    let fail_provider = Arc::new(AtomicBool::new(false));
    let entered_c = entered.clone();
    let gate_c = gate.clone();
    let hold_c = hold_request.clone();
    let fail_c = fail_provider.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake_provider = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let e = entered_c.clone();
            let g = gate_c.clone();
            let h = hold_c.clone();
            let f = fail_c.clone();
            async move {
                if h.load(Ordering::SeqCst) {
                    e.notify_one();
                    g.notified().await;
                }
                if f.load(Ordering::SeqCst) {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": "boom"})),
                    )
                } else {
                    (StatusCode::OK, Json(json!({"data": {"balance": 12.5}})))
                }
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, fake_provider).await;
    });

    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "live-token-123")
        .unwrap();

    let overrides = EndpointOverrides::new().with_base("traffmonetizer", format!("http://{addr}"));
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        overrides.clone(),
    );
    let sched_cfg = SchedulerConfig {
        collection_interval_minutes: NonZeroU32::new(60).unwrap(),
        collection_timeout: Some(Duration::from_secs(30)),
        updates_enabled: false,
        enabled_jobs: Some(&[Job::Collect]),
    };
    let (handle, owner) = driver_with_steps(
        sched_cfg,
        &[],
        jobs.clone(),
        ServerStoreStamps::new((*store).clone()),
        system_clock(),
    );
    let owner_task = tokio::spawn(owner);
    assert!(handle.snapshot().await.is_ok());

    let admin_key = "test-owner-admin-key-1234567890";
    let build_app = |sched: cashpilot_scheduler_runtime::Handle,
                     fleet: cashpilot_server_jobs::FleetHealthState| {
        build_routers_with_live_state(
            ServerRouterConfig {
                store: store.clone(),
                secret_key: Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
                bearer: BearerKeys {
                    admin: Some(Secret::new(admin_key)),
                    readonly: None,
                    fleet: None,
                    metrics: None,
                },
                secure_cookie: SecureCookiePolicy::Never,
                base_path_proxies: Vec::new(),
                session_epoch: 0.0,
                metrics_enabled: false,
                fleet_tls_enabled: false,
                collect_interval_minutes: 60,
                trusted_proxy: false,
                scheduler: Some(sched),
                rates: Some(jobs.rates.clone()),
                fixed_now: None,
            },
            false,
            Some(fleet),
            Some(jobs.network_stats.clone()),
        )
        .unwrap()
        .ui
    };
    let get_alerts = |app: Router| async move {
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
        body["alerts"].as_array().unwrap().clone()
    };

    let app = build_app(handle.clone(), jobs.fleet.clone());

    let wait_for_runs = |j: &ServerJobs, target: u64| {
        let j = j.clone();
        async move {
            for _ in 0..200 {
                if j.health_snapshot()
                    .job_runs
                    .get("collect")
                    .copied()
                    .unwrap_or(0)
                    >= target
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("timed out waiting for collect run count {target}");
        }
    };

    // 1. During an in-flight normal run, last_collection_attempt is false in SQLite,
    //    but the bell must NOT show a false "Collection run failed".
    handle.collect_now().await.unwrap();
    entered.notified().await;
    let during_alerts = get_alerts(app.clone()).await;
    assert!(
        !during_alerts.iter().any(|a| a["platform"] == "collection"),
        "in-flight run must not show false collection failure: {during_alerts:?}"
    );
    gate.notify_one();
    wait_for_runs(&jobs, 1).await;

    // 2. A run where every collector fails shows ONLY the service error, not "collection".
    hold_request.store(false, Ordering::SeqCst);
    fail_provider.store(true, Ordering::SeqCst);
    handle.collect_now().await.unwrap();
    wait_for_runs(&jobs, 2).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let all_failed_alerts = get_alerts(app.clone()).await;
    assert!(
        all_failed_alerts
            .iter()
            .any(|a| a["kind"] == "collector" && a["platform"] == "traffmonetizer"),
        "service error must appear when all collectors fail: {all_failed_alerts:?}"
    );
    assert!(
        !all_failed_alerts
            .iter()
            .any(|a| a["platform"] == "collection"),
        "all-collectors-failed run must not show 'Collection run failed': {all_failed_alerts:?}"
    );

    handle.shutdown();
    owner_task.abort();

    // 3. After a restart following a failed/interrupted run (last_collection_attempt = false),
    //    the scheduler restores CollectionAlert::Failed and the route MUST show it until a run ends.
    let settings2 = ServerSettings::read(&env).into_result().unwrap();
    let jobs2 = ServerJobs::new(
        (*store).clone(),
        settings2,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        overrides.clone(),
    );
    let (handle2, owner2) = driver_with_steps(
        sched_cfg,
        &[],
        jobs2.clone(),
        ServerStoreStamps::new((*store).clone()),
        system_clock(),
    );
    let owner2_task = tokio::spawn(owner2);
    assert!(handle2.snapshot().await.is_ok());
    let app2 = build_app(handle2.clone(), jobs2.fleet.clone());
    let restart_alerts = get_alerts(app2.clone()).await;
    assert!(
        restart_alerts.iter().any(|a| {
            a["platform"] == "collection" && a["error"] == "Collection run failed — see server logs"
        }),
        "restart after failed/interrupted run must restore collection failure alert: {restart_alerts:?}"
    );

    // Once a normal run finishes, the restored failure alert clears.
    fail_provider.store(false, Ordering::SeqCst);
    handle2.collect_now().await.unwrap();
    wait_for_runs(&jobs2, 1).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let recovered_alerts = get_alerts(app2.clone()).await;
    assert!(
        !recovered_alerts
            .iter()
            .any(|a| a["platform"] == "collection"),
        "restored failure must clear once a run ends: {recovered_alerts:?}"
    );

    // 4. When the collection start cannot be saved, the bell shows "Collection could not start".
    store
        .with_connection_mut(|c| {
            c.execute_batch(
                "CREATE TRIGGER fail_col_start_ins BEFORE INSERT ON collection_status \
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END; \
                 CREATE TRIGGER fail_col_start_upd BEFORE UPDATE ON collection_status \
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
        })
        .unwrap();
    let _ = handle2.collect_now().await;
    for _ in 0..100 {
        if handle2.snapshot().await.unwrap().health.alert
            == Some(cashpilot_scheduler::CollectionAlert::CouldNotStart)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let start_fail_alerts = get_alerts(app2.clone()).await;
    assert!(
        start_fail_alerts.iter().any(|a| {
            a["platform"] == "collection"
                && a["error"] == "Collection could not start — see server logs"
        }),
        "unwritable collection start must show 'Collection could not start': {start_fail_alerts:?}"
    );

    handle2.shutdown();
    owner2_task.abort();
}

#[tokio::test]
async fn warm_collector_alerts_masks_legacy_notice_for_viewer_and_owner_sessions() {
    use cashpilot_server_auth::{Role, SessionManager};

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, app, _admin_key) = build_live_app(dir.path(), EndpointOverrides::new());

    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES (
                    'notice',
                    'earnapp',
                    'Device sdk-node-0123456789abcdef0123456789ab9999 not linked — visit https://earnapp.com/r/sdk-node-0123456789abcdef0123456789ab9999?token=supersecret999',
                    datetime('now')
                 )",
                [],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES (
                    'collector',
                    'traffmonetizer',
                    'GET https://api.traffmonetizer.com/me?token=collectsecret888 failed',
                    datetime('now')
                 )",
                [],
            )?;
            c.execute(
                "INSERT INTO users (id, username, password, role) VALUES (1, 'owner1', 'unused', 'owner')",
                [],
            )?;
            c.execute(
                "INSERT INTO users (id, username, password, role) VALUES (2, 'viewer1', 'unused', 'viewer')",
                [],
            )
        })
        .unwrap();

    cashpilot_server_jobs::startup::warm_collector_alerts(&jobs);

    let mgr = SessionManager::new(
        &Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
        0.0,
        SecureCookiePolicy::Never,
    );
    let owner_cookie = format!(
        "cashpilot_session={}",
        mgr.create_token(1, "owner1", Role::Owner)
    );
    let viewer_cookie = format!(
        "cashpilot_session={}",
        mgr.create_token(2, "viewer1", Role::Viewer)
    );

    for (label, cookie) in [("viewer", viewer_cookie), ("owner", owner_cookie)] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/collector-alerts")
                    .header(header::COOKIE, cookie)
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
        let alerts = body["alerts"].as_array().unwrap();
        let notice = alerts
            .iter()
            .find(|a| a["kind"] == "notice" && a["platform"] == "earnapp")
            .unwrap_or_else(|| panic!("{label}: restored notice missing: {alerts:?}"));
        let notice_err = notice["error"].as_str().unwrap();
        assert!(
            !notice_err.contains("sdk-node-0123456789abcdef0123456789ab9999"),
            "{label}: full device id leaked in restored notice: {notice_err}"
        );
        assert!(
            !notice_err.contains("earnapp.com/r/sdk-node-0123456789abcdef0123456789ab9999"),
            "{label}: claim link leaked in restored notice: {notice_err}"
        );
        assert!(
            !notice_err.contains("supersecret999"),
            "{label}: token query param leaked in restored notice: {notice_err}"
        );

        let collector = alerts
            .iter()
            .find(|a| a["kind"] == "collector" && a["platform"] == "traffmonetizer")
            .unwrap_or_else(|| panic!("{label}: restored collector alert missing: {alerts:?}"));
        let col_err = collector["error"].as_str().unwrap();
        assert!(
            !col_err.contains("collectsecret888"),
            "{label}: token query param leaked in restored collector alert: {col_err}"
        );
    }
}

#[tokio::test]
async fn flatline_live_bell_survives_push_refusal_100_rows_check_failure_and_clears_on_growth() {
    use std::sync::Mutex;

    let dir = tempfile::tempdir().unwrap();
    let balance = Arc::new(Mutex::new(5.0_f64));
    let bal_c = balance.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake_provider = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let b = *bal_c.lock().unwrap();
            async move { Json(json!({"data": {"balance": b}})) }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, fake_provider).await;
    });

    // Closed local port so push delivery is refused and deletes the flatline DB row.
    let closed_port = {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };

    let overrides = EndpointOverrides::new().with_base("traffmonetizer", format!("http://{addr}"));
    let (store, jobs, app, admin_key) = build_live_app(dir.path(), overrides.clone());
    let jobs = jobs.with_notify(
        cashpilot_server_jobs::NotifyConfig::default()
            .with_webhook(format!("http://127.0.0.1:{closed_port}/hook")),
    );

    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "live-token-123")
        .unwrap();

    // Seed 12 days of flat readings (balance = 5.0 every day) with matching account_id
    // and backdate deployed_at so traffmonetizer is past the grace window and flatlined.
    let today = chrono::Utc::now().date_naive();
    let d15 = today - chrono::Duration::days(15);
    run_collect(&jobs, None).await;
    let (source, account_id): (String, String) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT source, account_id FROM earnings WHERE platform = 'traffmonetizer' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE deployments SET deployed_at = ?1, status = 'external' WHERE slug = 'traffmonetizer'",
                rusqlite::params![format!("{d15}T00:00:00+00:00")],
            )?;
            for days_ago in 1..=12 {
                let d = today - chrono::Duration::days(days_ago);
                c.execute(
                    "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                     VALUES ('traffmonetizer', ?1, ?2, ?3, 5.0, 'USD')",
                    rusqlite::params![source, account_id, d.to_string()],
                )?;
            }
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();

    let get_alerts = |router: Router| {
        let key = admin_key.clone();
        async move {
            let resp = router
                .oneshot(
                    Request::builder()
                        .method(Method::GET)
                        .uri("/api/collector-alerts")
                        .header(header::AUTHORIZATION, format!("Bearer {key}"))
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
            body["alerts"].as_array().unwrap().clone()
        }
    };

    // (a) Push refused: DB row is deleted on failed push, but the live bell MUST still show flatline.
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(20)).await;
    let db_flatline_rows: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'flatline' AND subject = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        db_flatline_rows, 0,
        "refused push should delete the flatline row for retry"
    );
    let alerts_a = get_alerts(app.clone()).await;
    assert!(
        alerts_a
            .iter()
            .any(|a| a["kind"] == "flatline" && a["platform"] == "traffmonetizer"),
        "flatline must stay in live bell after push refusal: {alerts_a:?}"
    );

    // (b) 100+ newer alert rows: flatline still appears in live bell.
    store
        .with_connection(|c| {
            for i in 0..110 {
                c.execute(
                    "INSERT INTO alerts (kind, subject, message, created_at)
                     VALUES ('worker', ?1, 'offline', datetime('now', '+1 minute'))",
                    rusqlite::params![format!("w-{i}")],
                )?;
            }
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(20)).await;
    let alerts_b = get_alerts(app.clone()).await;
    assert!(
        alerts_b
            .iter()
            .any(|a| a["kind"] == "flatline" && a["platform"] == "traffmonetizer"),
        "flatline must stay in live bell with >100 newer alert rows: {alerts_b:?}"
    );

    // (c) Flatline check itself fails: live bell shows "The flatline check itself failed".
    store
        .with_connection(|c| {
            c.execute(
                "INSERT OR IGNORE INTO source_accounts (platform, source, account_id)
                 VALUES ('broken_flatline', 'server', 'bad')",
                [],
            )?;
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('broken_flatline', 'server', 'bad', ?1, 'not-a-number', 'USD')",
                rusqlite::params![today.to_string()],
            )
        })
        .unwrap();
    run_collect(&jobs, None).await;
    let alerts_c = get_alerts(app.clone()).await;
    assert!(
        alerts_c.iter().any(|a| {
            a["kind"] == "flatline"
                && a["platform"] == "flatline check"
                && a["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("The flatline check itself failed")
        }),
        "flatline check failure must appear in live bell: {alerts_c:?}"
    );

    // (d) Growth removes the flatline entry from the live bell.
    store
        .with_connection(|c| {
            c.execute(
                "DELETE FROM earnings WHERE platform = 'broken_flatline'",
                [],
            )
        })
        .unwrap();
    *balance.lock().unwrap() = 6.5;
    run_collect(&jobs, None).await;
    let alerts_d = get_alerts(app.clone()).await;
    assert!(
        !alerts_d.iter().any(|a| a["kind"] == "flatline"),
        "growth must remove flatline entry from live bell: {alerts_d:?}"
    );

    // (e) After a restart, stored flatline row is shown until the first run replaces it.
    store
        .with_connection(|c| {
            c.execute("DELETE FROM alerts", [])?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('flatline', 'traffmonetizer', 'Traffmonetizer has been flat', datetime('now'))",
                [],
            )
        })
        .unwrap();
    drop((store, jobs, app));
    let (_store2, jobs2, app2, _) = build_live_app(dir.path(), overrides);
    cashpilot_server_jobs::startup::warm_collector_alerts(&jobs2);
    let alerts_before_run = get_alerts(app2.clone()).await;
    assert!(
        alerts_before_run
            .iter()
            .any(|a| a["kind"] == "flatline" && a["platform"] == "traffmonetizer"),
        "stored flatline row must appear after restart before first run: {alerts_before_run:?}"
    );
    run_collect(&jobs2, None).await;
    let alerts_after_run = get_alerts(app2.clone()).await;
    assert!(
        !alerts_after_run.iter().any(|a| a["kind"] == "flatline"),
        "first run after restart must replace stored flatline row: {alerts_after_run:?}"
    );
}

#[tokio::test]
async fn pending_payout_bell_uses_format_amount_rebuilds_from_table_and_handles_missing_amount() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _jobs, app, admin_key) = build_live_app(dir.path(), EndpointOverrides::new());

    store
        .with_connection(|c| {
            // Small crypto payout (0.0006139 BTC) with no alerts row.
            c.execute(
                "INSERT INTO payouts (platform, amount, currency, confirmed, detected_at)
                 VALUES ('ocean', 0.0006139, 'BTC', 0, datetime('now'))",
                [],
            )?;
            // USD payout WITH a long stored alert row: must rebuild from payouts table.
            c.execute(
                "INSERT INTO payouts (platform, amount, currency, confirmed, detected_at)
                 VALUES ('honeygain', 45.0, 'USD', 0, datetime('now'))",
                [],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('payout', 'honeygain', 'Old long stored payout alert message that should not be reused', datetime('now'))",
                [],
            )?;
            // Unconfirmed payout with non-numeric / missing amount -> alert.payout.pending_unknown.
            c.execute(
                "INSERT INTO payouts (platform, amount, currency, confirmed, detected_at)
                 VALUES ('earnapp', '', 'USD', 0, datetime('now'))",
                [],
            )?;
            // Answered (confirmed = 1) payout with stale alert row -> must NOT appear in bell.
            c.execute(
                "INSERT INTO payouts (platform, amount, currency, confirmed, detected_at)
                 VALUES ('grass', 10.0, 'USD', 1, datetime('now'))",
                [],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('payout', 'grass', 'Stale answered payout alert', datetime('now'))",
                [],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();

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
    let alerts = body["alerts"].as_array().unwrap();

    let ocean = alerts
        .iter()
        .find(|a| a["kind"] == "payout" && a["platform"] == "ocean")
        .unwrap_or_else(|| panic!("ocean payout missing: {alerts:?}"));
    assert_eq!(
        ocean["error"].as_str().unwrap(),
        "Balance dropped by 0.0006139 BTC — was this a payout? Confirm or reject it."
    );

    let honeygain = alerts
        .iter()
        .find(|a| a["kind"] == "payout" && a["platform"] == "honeygain")
        .unwrap_or_else(|| panic!("honeygain payout missing: {alerts:?}"));
    assert_eq!(
        honeygain["error"].as_str().unwrap(),
        "Balance dropped by 45.00 USD — was this a payout? Confirm or reject it."
    );

    let earnapp = alerts
        .iter()
        .find(|a| a["kind"] == "payout" && a["platform"] == "earnapp")
        .unwrap_or_else(|| panic!("earnapp payout missing: {alerts:?}"));
    assert_eq!(
        earnapp["error"].as_str().unwrap(),
        "A balance drop looks like a payout — confirm or reject it."
    );

    assert!(
        !alerts
            .iter()
            .any(|a| a["kind"] == "payout" && a["platform"] == "grass"),
        "confirmed payout must not appear in bell: {alerts:?}"
    );
}

#[tokio::test]
async fn device_ids_and_links_respect_role_and_eligibility_and_disabled_hides_collector() {
    use cashpilot_server_auth::{Role, SessionManager};

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, app, _admin_key) = build_live_app(dir.path(), EndpointOverrides::new());

    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO users (id, username, password, role) VALUES (1, 'owner1', 'unused', 'owner')",
                [],
            )?;
            c.execute(
                "INSERT INTO users (id, username, password, role) VALUES (2, 'viewer1', 'unused', 'viewer')",
                [],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('account_disabled', 'traffmonetizer', 'Account disabled', datetime('now'))",
                [],
            )
        })
        .unwrap();

    let mut notice = LiveBellEntry::simple(
        "notice",
        "earnapp",
        "A deployed device is not on your EarnApp account: ...9999.",
    );
    notice.devices.push(UnlinkedDeviceInfo {
        id: "sdk-node-0123456789abcdef0123456789ab9999".to_owned(),
        masked: "...9999".to_owned(),
        url: "https://earnapp.com/r/sdk-node-0123456789abcdef0123456789ab9999".to_owned(),
    });
    notice.device_steps = Some("Open EarnApp and add the device.".to_owned());

    let col_disabled = LiveBellEntry::simple("collector", "traffmonetizer", "401 Unauthorized");

    jobs.fleet.mark_collection_finished();
    jobs.fleet
        .set_collector_alerts_with_disabled(vec![notice, col_disabled], &jobs.catalog);

    let mgr = SessionManager::new(
        &Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
        0.0,
        SecureCookiePolicy::Never,
    );
    let owner_cookie = format!(
        "cashpilot_session={}",
        mgr.create_token(1, "owner1", Role::Owner)
    );
    let viewer_cookie = format!(
        "cashpilot_session={}",
        mgr.create_token(2, "viewer1", Role::Viewer)
    );

    let fetch = |cookie: String| {
        let router = app.clone();
        async move {
            let resp = router
                .oneshot(
                    Request::builder()
                        .method(Method::GET)
                        .uri("/api/collector-alerts")
                        .header(header::COOKIE, cookie)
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
            body["alerts"].as_array().unwrap().clone()
        }
    };

    // Viewer session: must NOT receive devices list.
    let viewer_alerts = fetch(viewer_cookie).await;
    let viewer_ea = viewer_alerts
        .iter()
        .find(|a| a["kind"] == "notice" && a["platform"] == "earnapp")
        .unwrap();
    assert!(
        viewer_ea.get("devices").is_none(),
        "viewer session must not receive device ids: {viewer_ea:?}"
    );

    // Owner session BEFORE earnapp is in_use (link_shown == false):
    // receives devices list with id, but url must be empty "".
    let owner_alerts_before = fetch(owner_cookie.clone()).await;
    let owner_ea_before = owner_alerts_before
        .iter()
        .find(|a| a["kind"] == "notice" && a["platform"] == "earnapp")
        .unwrap();
    let devs_before = owner_ea_before["devices"].as_array().unwrap();
    assert_eq!(devs_before.len(), 1);
    assert_eq!(
        devs_before[0]["id"],
        json!("sdk-node-0123456789abcdef0123456789ab9999")
    );
    assert_eq!(
        devs_before[0]["url"],
        json!(""),
        "device link must stay hidden when service is not eligible"
    );

    // Disabled account must hide collector entry for traffmonetizer.
    assert!(
        owner_alerts_before
            .iter()
            .any(|a| a["kind"] == "account_disabled" && a["platform"] == "traffmonetizer"),
        "account_disabled must appear: {owner_alerts_before:?}"
    );
    assert!(
        !owner_alerts_before
            .iter()
            .any(|a| a["kind"] == "collector" && a["platform"] == "traffmonetizer"),
        "collector entry must be hidden beside account_disabled: {owner_alerts_before:?}"
    );

    // Owner session AFTER earnapp is deployed (link_shown == true): url is shown.
    store.save_deployment("earnapp", "running", "{}").unwrap();
    let owner_alerts_after = fetch(owner_cookie).await;
    let owner_ea_after = owner_alerts_after
        .iter()
        .find(|a| a["kind"] == "notice" && a["platform"] == "earnapp")
        .unwrap();
    let devs_after = owner_ea_after["devices"].as_array().unwrap();
    assert_eq!(
        devs_after[0]["url"],
        json!("https://earnapp.com/r/sdk-node-0123456789abcdef0123456789ab9999")
    );
}

#[tokio::test]
async fn scheduler_skip_and_timeout_surface_in_bell_and_metrics() {
    use cashpilot_scheduler::{CollectionAlert, Config as SchedulerConfig, Job};
    use cashpilot_scheduler_runtime::{driver_with_steps, system_clock};
    use cashpilot_server_jobs::ServerStoreStamps;
    use std::num::NonZeroU32;

    let dir = tempfile::tempdir().unwrap();
    let entered = Arc::new(Notify::new());
    let never = Arc::new(Notify::new());
    let entered_c = entered.clone();
    let never_c = never.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake_provider = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let e = entered_c.clone();
            let n = never_c.clone();
            async move {
                e.notify_one();
                n.notified().await;
                Json(json!({"data": {"balance": 1.0}}))
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, fake_provider).await;
    });

    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-hang")
        .unwrap();

    let overrides = EndpointOverrides::new().with_base("traffmonetizer", format!("http://{addr}"));
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        overrides,
    );
    let sched_cfg = SchedulerConfig {
        collection_interval_minutes: NonZeroU32::new(60).unwrap(),
        collection_timeout: Some(Duration::from_millis(250)),
        updates_enabled: false,
        enabled_jobs: Some(&[Job::Collect]),
    };
    let (handle, owner) = driver_with_steps(
        sched_cfg,
        &[],
        jobs.clone(),
        ServerStoreStamps::new((*store).clone()),
        system_clock(),
    );
    let owner_task = tokio::spawn(owner);
    assert!(handle.snapshot().await.is_ok());

    let admin_key = "test-owner-admin-key-1234567890";
    let app = build_routers_with_live_state(
        ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
            bearer: BearerKeys {
                admin: Some(Secret::new(admin_key)),
                readonly: None,
                fleet: None,
                metrics: None,
            },
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            session_epoch: 0.0,
            metrics_enabled: true,
            fleet_tls_enabled: false,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: Some(handle.clone()),
            rates: Some(jobs.rates.clone()),
            fixed_now: None,
        },
        false,
        Some(jobs.fleet.clone()),
        Some(jobs.network_stats.clone()),
    )
    .unwrap()
    .ui;

    let get_bell = || {
        let router = app.clone();
        async move {
            let resp = router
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
            serde_json::from_slice::<Value>(
                &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap()
        }
    };

    let scrape_metrics = || {
        let router = app.clone();
        async move {
            let resp = router
                .oneshot(
                    Request::builder()
                        .method(Method::GET)
                        .uri("/metrics")
                        .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            String::from_utf8(
                axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap()
        }
    };

    let metric_val = |text: &str, name: &str| -> f64 {
        text.lines()
            .find(|l| l.starts_with(name))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
    };

    let before_metrics = scrape_metrics().await;
    let skips_before = metric_val(&before_metrics, "cashpilot_collection_lock_skips_total ");
    let timeouts_before = metric_val(&before_metrics, "cashpilot_collection_timeouts_total ");
    let duration_count_before = metric_val(
        &before_metrics,
        "cashpilot_collection_duration_seconds_count ",
    );
    let duration_sum_before = metric_val(
        &before_metrics,
        "cashpilot_collection_duration_seconds_sum ",
    );
    // Backdate last_collection_finished so timeout must reset age (not stay stale).
    if let Ok(mut g) = jobs.fleet.inner.lock() {
        g.last_collection_finished = std::time::Instant::now()
            .checked_sub(Duration::from_secs(10_000))
            .unwrap_or_else(std::time::Instant::now);
    }

    // Start hanging collection, then trigger 2 overlapping runs to produce RepeatedSkips(2).
    handle.collect_now().await.unwrap();
    entered.notified().await;
    handle.collect_now().await.unwrap();
    handle.collect_now().await.unwrap();

    for _ in 0..50 {
        if matches!(
            handle.snapshot().await.unwrap().health.alert,
            Some(CollectionAlert::RepeatedSkips(_))
        ) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let skip_bell = get_bell().await;
    let skip_alerts = skip_bell["alerts"].as_array().unwrap();
    assert!(
        skip_alerts.iter().any(|a| {
            a["platform"] == "collection"
                && a["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Collection skipped 2 times in a row")
        }),
        "2 consecutive skips must appear in bell: {skip_alerts:?}"
    );
    let skips_after = metric_val(
        &scrape_metrics().await,
        "cashpilot_collection_lock_skips_total ",
    );
    assert!(
        skips_after >= skips_before + 2.0,
        "collection_lock_skips_total must increment: before={skips_before} after={skips_after}"
    );

    // Wait for the 250ms timeout to fire.
    for _ in 0..100 {
        if handle.snapshot().await.unwrap().health.alert == Some(CollectionAlert::TimedOut) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let timeout_bell = get_bell().await;
    let timeout_alerts = timeout_bell["alerts"].as_array().unwrap();
    assert!(
        timeout_alerts.iter().any(|a| {
            a["platform"] == "collection"
                && a["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Collection run timed out")
        }),
        "timeout must appear in bell: {timeout_alerts:?}"
    );
    assert_eq!(
        timeout_bell["collection_stale"],
        json!(false),
        "timed-out run must mark collection finished so bell is not stale"
    );
    assert!(
        jobs.fleet.last_collection_age_secs() < 60,
        "timed-out run must reset last_collection_finished age (got {}s)",
        jobs.fleet.last_collection_age_secs()
    );
    let rendered = scrape_metrics().await;
    let timeouts_after = metric_val(&rendered, "cashpilot_collection_timeouts_total ");
    assert!(
        timeouts_after >= timeouts_before + 1.0,
        "collection_timeouts_total must increment: before={timeouts_before} after={timeouts_after}"
    );
    let duration_count_after =
        metric_val(&rendered, "cashpilot_collection_duration_seconds_count ");
    assert!(
        duration_count_after >= duration_count_before + 1.0,
        "timed-out run must observe collection_duration_seconds: before={duration_count_before} after={duration_count_after}"
    );
    let duration_sum_after = metric_val(&rendered, "cashpilot_collection_duration_seconds_sum ");
    assert!(
        duration_sum_after - duration_sum_before >= 0.2,
        "timed-out run must record how long it ran: before={duration_sum_before} after={duration_sum_after}"
    );

    handle.shutdown();
    owner_task.abort();
}

#[tokio::test]
async fn warm_collector_alerts_masks_deployed_proxyrack_uuid_for_viewer() {
    use cashpilot_server_auth::{Role, SessionManager};

    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, app, _admin_key) = build_live_app(dir.path(), EndpointOverrides::new());
    let deployed_uuid = "550e8400-e29b-41d4-a716-446655440000";
    let enc_spec = store
        .fernet()
        .encrypt_value(&format!(r#"{{"env":{{"UUID":"{deployed_uuid}"}}}}"#))
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (1, 'box-1', 'cid-1', 'http://box1', 'online', '[]', '{}', '2099-01-01 00:00:00')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted)
                 VALUES ('proxyrack', 1, ?1)",
                [&enc_spec],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('notice', 'proxyrack', ?1, datetime('now'))",
                [format!("Device {deployed_uuid} is not linked")],
            )?;
            c.execute(
                "INSERT INTO users (id, username, password, role) VALUES (2, 'viewer1', 'unused', 'viewer')",
                [],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();

    cashpilot_server_jobs::startup::warm_collector_alerts(&jobs);

    let mgr = SessionManager::new(
        &Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
        0.0,
        SecureCookiePolicy::Never,
    );
    let viewer_cookie = format!(
        "cashpilot_session={}",
        mgr.create_token(2, "viewer1", Role::Viewer)
    );
    let resp = app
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
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let alerts = body["alerts"].as_array().unwrap();
    let pr = alerts
        .iter()
        .find(|a| a["kind"] == "notice" && a["platform"] == "proxyrack")
        .unwrap_or_else(|| panic!("proxyrack notice missing: {alerts:?}"));
    let err = pr["error"].as_str().unwrap();
    assert!(
        !err.contains(deployed_uuid),
        "deployed proxyrack UUID must be masked for viewer: {err}"
    );
    assert!(
        err.contains("...0000"),
        "expected masked suffix ...0000 in restored notice: {err}"
    );
}

async fn start_toggleable_ntfy() -> (
    String,
    Arc<std::sync::atomic::AtomicU16>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
    let status = Arc::new(AtomicU16::new(500));
    let hits = Arc::new(AtomicUsize::new(0));
    let st = status.clone();
    let h = hits.clone();
    let app = Router::new().fallback(move || {
        let st = st.clone();
        let h = h.clone();
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            let code = StatusCode::from_u16(st.load(Ordering::SeqCst))
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            (code, "ntfy")
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/alerts"), status, hits)
}

/// The bell alert of one platform's collector.
async fn collector_alert(app: &Router, key: &str, platform: &str) -> Value {
    fetch_bell_alerts(app.clone(), key)
        .await
        .into_iter()
        .find(|a| a["kind"] == "collector" && a["platform"] == platform)
        .unwrap_or_else(|| panic!("no collector alert for {platform}"))
}

/// A login that never worked is refused, not expired: `never_read` says so until this
/// server's collector has read the service once, and never again after that.
#[tokio::test]
async fn a_refused_login_is_never_read_until_it_worked_once() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let accepts = Arc::new(AtomicBool::new(false));
    let accepts_c = accepts.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let provider = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let ok = accepts_c.load(Ordering::SeqCst);
            async move {
                if ok {
                    (StatusCode::OK, Json(json!({"data": {"balance": 5.5}})))
                } else {
                    (StatusCode::UNAUTHORIZED, Json(json!({})))
                }
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, provider).await;
    });
    let overrides = EndpointOverrides::new().with_base("traffmonetizer", format!("http://{addr}"));
    let (store, jobs, app, key) = build_live_app(dir.path(), overrides);
    // Containers run, and no balance was ever read.
    store
        .save_deployment("traffmonetizer", "running", "{}")
        .unwrap();
    store.set_config("traffmonetizer_token", "made-up").unwrap();
    // A worker's own reading does not show that the login here ever worked.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source) \
                 VALUES ('traffmonetizer', 1.0, 'USD', '2026-12-01', 'worker-1')",
                [],
            )
        })
        .unwrap();

    run_collect(&jobs, None).await;
    let refused = collector_alert(&app, &key, "traffmonetizer").await;
    assert_eq!(refused["category"], "auth", "{refused}");
    assert_eq!(refused["never_read"], true, "{refused}");

    accepts.store(true, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    assert!(
        fetch_bell_alerts(app.clone(), &key)
            .await
            .iter()
            .all(|a| a["platform"] != "traffmonetizer")
    );

    // The same login stops working, then a changed one, which retires the old balance.
    accepts.store(false, Ordering::SeqCst);
    for token in ["made-up", "renewed"] {
        store.set_config("traffmonetizer_token", token).unwrap();
        run_collect(&jobs, None).await;
        let expired = collector_alert(&app, &key, "traffmonetizer").await;
        assert_eq!(expired["category"], "auth", "{expired}");
        assert!(expired.get("never_read").is_none(), "{token}: {expired}");
    }

    // Only a refused login carries it: an outage says nothing about the login.
    let mut outage = LiveBellEntry::simple("collector", "honeygain", "timeout");
    outage.category = Some("transient".to_owned());
    jobs.fleet
        .set_collector_alerts_with_disabled(vec![outage], &jobs.catalog);
    let outage = collector_alert(&app, &key, "honeygain").await;
    assert!(outage.get("never_read").is_none(), "{outage}");
}

/// After a restart the bell is restored from the alerts table and says the same.
#[tokio::test]
async fn a_restored_refused_login_says_never_read() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _jobs, app, key) = build_live_app(dir.path(), EndpointOverrides::new());
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO alerts (kind, subject, message, category, created_at) \
                 VALUES ('collector', 'honeygain', '401', 'auth', datetime('now'))",
                [],
            )
        })
        .unwrap();
    let refused = collector_alert(&app, &key, "honeygain").await;
    assert_eq!(refused["never_read"], true, "{refused}");
}

async fn fetch_bell_alerts(app: Router, admin_key: &str) -> Vec<Value> {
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
    body["alerts"].as_array().unwrap().clone()
}

async fn assert_failed_push_retains_health_alert_across_restart(
    kind: &str,
    subject: &str,
    expected_platform: &str,
    message: &str,
) {
    use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
    use cashpilot_server_jobs::NotifyConfig;
    use cashpilot_server_jobs::notify::{device_masks, push_alert};
    use std::sync::atomic::Ordering;

    let (ntfy_url, ntfy_status, ntfy_hits) = start_toggleable_ntfy().await;
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, app, admin_key) = build_live_app(dir.path(), EndpointOverrides::new());
    let jobs = jobs.with_notify(NotifyConfig::default().with_ntfy(&ntfy_url));
    let now = chrono::Utc::now();

    let alert_id = store
        .with_connection_mut(|conn| {
            let masks = device_masks(&jobs.catalog, None);
            let mut ns = NotificationStore::new(conn, &masks)?;
            ns.record_alert(&StoreAlert::new(kind, subject, message), now)
        })
        .unwrap()
        .expect("initial alert must be recorded");

    // Push fails (500): must stay in bell immediately.
    let settled_ok = push_alert(&jobs, kind, subject, "Alert", message, alert_id, None, now).await;
    assert!(!settled_ok, "failed push for {kind} should request retry");
    assert_eq!(ntfy_hits.load(Ordering::SeqCst), 1);

    let before_restart = fetch_bell_alerts(app.clone(), &admin_key).await;
    assert!(
        before_restart
            .iter()
            .any(|a| a["kind"] == kind && a["platform"] == expected_platform),
        "{kind} alert must remain in GET /api/collector-alerts after failed push: {before_restart:?}"
    );

    // Simulate full server restart: reopen store, warm bell, rebuild router.
    drop((store, jobs, app));
    let (store2, jobs2, app2, admin_key2) = build_live_app(dir.path(), EndpointOverrides::new());
    let jobs2 = jobs2.with_notify(NotifyConfig::default().with_ntfy(&ntfy_url));
    cashpilot_server_jobs::startup::warm_collector_alerts(&jobs2);

    let after_restart = fetch_bell_alerts(app2.clone(), &admin_key2).await;
    assert!(
        after_restart
            .iter()
            .any(|a| a["kind"] == kind && a["platform"] == expected_platform),
        "{kind} alert must remain in GET /api/collector-alerts after restart: {after_restart:?}"
    );

    // Next cycle retries the push, and once ntfy recovers (200) it settles without duplicate pushes.
    let retry_id = store2
        .with_connection_mut(|conn| {
            let masks = device_masks(&jobs2.catalog, None);
            let mut ns = NotificationStore::new(conn, &masks)?;
            ns.record_alert(&StoreAlert::new(kind, subject, message), now)
        })
        .unwrap()
        .expect("failed push must remain retryable on next cycle");
    assert_eq!(retry_id, alert_id);

    ntfy_status.store(200, Ordering::SeqCst);
    let ok = push_alert(&jobs2, kind, subject, "Alert", message, retry_id, None, now).await;
    assert!(
        ok,
        "retry push for {kind} must succeed once target recovers"
    );
    assert_eq!(ntfy_hits.load(Ordering::SeqCst), 2);

    let deduped = store2
        .with_connection_mut(|conn| {
            let masks = device_masks(&jobs2.catalog, None);
            let mut ns = NotificationStore::new(conn, &masks)?;
            ns.record_alert(&StoreAlert::new(kind, subject, message), now)
        })
        .unwrap();
    assert_eq!(
        deduped, None,
        "{kind} alert must be deduped after successful retry push"
    );
}

#[tokio::test]
async fn failed_push_keeps_worker_alert_in_bell_and_after_restart() {
    use cashpilot_server_jobs::NotifyConfig;
    use cashpilot_server_jobs::jobs::stale_workers::run_stale_workers_at;
    use std::sync::atomic::Ordering;

    let (ntfy_url, ntfy_status, ntfy_hits) = start_toggleable_ntfy().await;
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, app, admin_key) = build_live_app(dir.path(), EndpointOverrides::new());
    let jobs = jobs.with_notify(NotifyConfig::default().with_ntfy(&ntfy_url));
    let now = chrono::Utc::now();
    let stale_hb = (now - chrono::Duration::minutes(20))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (name, url, client_id, status, last_heartbeat)
                 VALUES ('box-alpha', 'http://127.0.0.1:9090', 'cid-alpha', 'online', ?1)",
                [&stale_hb],
            )
        })
        .unwrap();

    run_stale_workers_at(&jobs, now, std::time::Instant::now()).await;
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
    assert_eq!(ntfy_hits.load(Ordering::SeqCst), 1);

    let before_restart = fetch_bell_alerts(app.clone(), &admin_key).await;
    assert!(
        before_restart
            .iter()
            .any(|a| a["kind"] == "worker" && a["platform"] == "box-alpha"),
        "worker alert must remain in bell after failed push: {before_restart:?}"
    );

    drop((store, jobs, app));
    let (_store2, jobs2, app2, admin_key2) = build_live_app(dir.path(), EndpointOverrides::new());
    let jobs2 = jobs2.with_notify(NotifyConfig::default().with_ntfy(&ntfy_url));
    cashpilot_server_jobs::startup::warm_collector_alerts(&jobs2);

    let after_restart = fetch_bell_alerts(app2.clone(), &admin_key2).await;
    assert!(
        after_restart
            .iter()
            .any(|a| a["kind"] == "worker" && a["platform"] == "box-alpha"),
        "worker alert must remain in bell after restart: {after_restart:?}"
    );

    // Retry succeeds after recovery of ntfy.
    ntfy_status.store(200, Ordering::SeqCst);
    run_stale_workers_at(
        &jobs2,
        now + chrono::Duration::minutes(1),
        std::time::Instant::now(),
    )
    .await;
    jobs2.fleet.drain_pushes(Duration::from_secs(5)).await;
    assert!(
        ntfy_hits.load(Ordering::SeqCst) >= 2,
        "worker alert must retry push on next sweep"
    );
}

#[tokio::test]
async fn failed_push_keeps_container_alert_in_bell_and_after_restart() {
    assert_failed_push_retains_health_alert_across_restart(
        "container",
        "honeygain",
        "honeygain",
        "Honeygain has been stopped for over 30 minutes.",
    )
    .await;
}

#[tokio::test]
async fn failed_push_keeps_missing_alert_in_bell_and_after_restart() {
    assert_failed_push_retains_health_alert_across_restart(
        "missing",
        "earnapp",
        "earnapp",
        "EarnApp is missing from worker box-1.",
    )
    .await;
}

#[tokio::test]
async fn failed_push_keeps_proxied_alert_in_bell_and_after_restart() {
    assert_failed_push_retains_health_alert_across_restart(
        "proxied",
        "honeygain@box-1#7",
        "honeygain",
        "Proxied Honeygain copy on box-1 is down.",
    )
    .await;
}

#[tokio::test]
async fn failed_push_keeps_stall_alert_in_bell_and_after_restart() {
    assert_failed_push_retains_health_alert_across_restart(
        "stall",
        "earnapp@box-1",
        "earnapp",
        "EarnApp traffic stalled on box-1.",
    )
    .await;
}

#[tokio::test]
async fn failed_push_keeps_docker_alert_in_bell_and_after_restart() {
    assert_failed_push_retains_health_alert_across_restart(
        "docker",
        "cid-docker-box",
        "cid-docker-box",
        "Worker lost Docker access.",
    )
    .await;
}

#[tokio::test]
async fn a_disabled_account_keeps_its_support_contact_while_money_is_left_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, app, admin_key) = build_live_app(dir.path(), EndpointOverrides::new());
    jobs.fleet.mark_collection_finished();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('account_disabled', 'antgain', 'disabled', datetime('now'))",
                [],
            )
        })
        .unwrap();

    let bell = async || {
        let alerts = fetch_bell_alerts(app.clone(), &admin_key).await;
        let found = alerts.into_iter().find(|a| a["platform"] == "antgain");
        found.expect("the disabled account is in the bell")
    };

    // Nothing uses the service: only its referral signup may be shown, here as in every card.
    let unused = bell().await;
    assert_eq!(unused["kind"], "account_disabled");
    assert_eq!(unused["name"], "AntGain");
    assert_eq!(unused["support_url"], "");

    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('antgain', 'server', '', date('now'), 3.0, 'USD')",
                [],
            )
        })
        .unwrap();
    let owed = bell().await;
    assert_eq!(owed["support_url"], "https://antgain.app/contact");
}

/// A clear that fails keeps the login, and it must not leave the lock or a transaction behind.
#[tokio::test]
async fn a_failed_clear_and_two_clears_at_once_stop_no_later_reading() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let provider = Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 5.5}})) }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, provider).await;
    });
    let overrides = EndpointOverrides::new().with_base("traffmonetizer", format!("http://{addr}"));
    let (store, jobs, app, key) = build_live_app(dir.path(), overrides);
    store
        .save_deployment("traffmonetizer", "running", "{}")
        .unwrap();
    store.set_config("traffmonetizer_token", "made-up").unwrap();
    let clear = || {
        let request = Request::builder()
            .method(Method::DELETE)
            .uri("/api/config/traffmonetizer")
            .header(header::AUTHORIZATION, format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap();
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap().status() }
    };
    let readings = || -> i64 {
        store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM earnings WHERE platform = 'traffmonetizer'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
    };
    let sql = |text: &str| store.with_connection(|c| c.execute_batch(text)).unwrap();

    // The second half of the clear fails, after the login is already deleted.
    sql(
        "INSERT INTO alerts (kind, subject, message) VALUES ('collector', 'traffmonetizer', 'x');
         CREATE TRIGGER broken_clear BEFORE DELETE ON alerts
         BEGIN SELECT RAISE(FAIL, 'disk'); END;",
    );
    for _ in 0..2 {
        assert_eq!(clear().await, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            store.get_config("traffmonetizer_token").unwrap().as_deref(),
            Some("made-up")
        );
    }
    sql("DROP TRIGGER broken_clear; DELETE FROM alerts;");
    tokio::time::timeout(Duration::from_secs(20), run_collect(&jobs, None))
        .await
        .expect("the failed clear left the lock taken");
    assert_eq!(readings(), 1);

    assert_eq!(
        tokio::join!(clear(), clear()),
        (StatusCode::OK, StatusCode::OK)
    );
    assert_eq!(store.get_config("traffmonetizer_token").unwrap(), None);
    sql("DELETE FROM earnings");
    store.set_config("traffmonetizer_token", "renewed").unwrap();
    tokio::time::timeout(Duration::from_secs(20), run_collect(&jobs, None))
        .await
        .expect("the two clears left the lock taken");
    assert_eq!(readings(), 1);
}
