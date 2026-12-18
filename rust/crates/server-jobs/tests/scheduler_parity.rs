use std::num::NonZeroU32;
use std::time::Duration;

use axum::{
    Json, Router,
    routing::{get, post},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::{BEFORE_START, Config as SchedulerConfig, Job, Outcome};
use cashpilot_scheduler_runtime::{Jobs, Stamp, Stamps, Step, driver, system_clock};
use cashpilot_server_jobs::{ServerJobs, ServerStoreStamps, jobs};
use cashpilot_store_server::{NewEarning, OpenOptions, ServerStore};
use chrono::Utc;
use serde_json::json;
use tokio::net::TcpListener;

async fn spawn_mock(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn durable_stamps_persist_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    {
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
        let stamps = ServerStoreStamps::new(store);
        assert_eq!(stamps.restore().await.last_collection_attempt, None);
        stamps.save(Stamp::Success).await.unwrap();
        stamps
            .save(Stamp::Vacuum(Duration::from_secs(1_766_000_000)))
            .await
            .unwrap();
    }
    // Reopen fresh ServerStore from disk and verify durable stamps survived restart.
    let (store2, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let stamps2 = ServerStoreStamps::new(store2);
    let restored = stamps2.restore().await;
    assert_eq!(restored.last_collection_attempt, Some(true));
    assert_eq!(
        restored.last_vacuum_at,
        Some(Duration::from_secs(1_766_000_000))
    );
}

#[tokio::test]
async fn all_18_startup_steps_and_19_interval_jobs_execute_with_real_store() {
    let router = Router::new()
        // Honeygain mock for `collect`
        .route(
            "/api/v1/users/tokens",
            post(|| async { Json(json!({"data": {"access_token": "hg-tok"}})) }),
        )
        .route(
            "/api/v1/users/balances",
            get(|| async { Json(json!({"data": {"payout": {"usd_cents": 1525}}})) }),
        )
        // ProxyRack device add for `retry_device_links`
        .route(
            "/api/device/add",
            post(|| async { Json(json!({"status": "success"})) }),
        )
        // GitHub release & advisory mocks for `update_check*`
        .route(
            "/repos/GeiserX/CashPilot/releases/latest",
            get(|| async { Json(json!({"tag_name": "v4.0.0"})) }),
        )
        .route(
            "/repos/GeiserX/CashPilot-android/releases/latest",
            get(|| async { Json(json!({"tag_name": "v2.0.0"})) }),
        )
        .route(
            "/repos/GeiserX/CashPilot/security-advisories",
            get(|| async { Json(json!([])) }),
        )
        // CoinGecko mock for `exchange_rates`
        .route(
            "/api/v3/simple/price",
            get(|| async {
                Json(json!({
                    "bitcoin": {"usd": 95000.0},
                    "mysterium": {"usd": 0.08}
                }))
            }),
        )
        // Mysterium claim mock for `claims_tick`
        .route(
            "/api/v2/auth/login",
            post(|| async { Json(json!({"accessToken": "m-acc", "refreshToken": "m-ref"})) }),
        )
        .route(
            "/api/v2/daily-reward",
            get(|| async { Json(json!({"status": "available", "amount": 0.2})) }),
        )
        .route(
            "/api/v2/daily-reward/claim",
            post(|| async { Json(json!({"txHash": "0xabc", "amount": 0.2})) }),
        );

    let base = spawn_mock(router).await;
    let dir = tempfile::tempdir().unwrap();
    let token_file = dir.path().join("umbrel_token");
    std::fs::write(&token_file, "umbrel-secret-tok\n").unwrap();

    let env = Env::from_pairs([
        ("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap()),
        (
            "CASHPILOT_UMBREL_SETUP_TOKEN_FILE",
            token_file.to_str().unwrap(),
        ),
    ]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Seed data for all 19 jobs:
    store.set_background_locale("es").unwrap();
    store.set_config("honeygain_email", "a@b.com").unwrap();
    store.set_config("honeygain_password", "pw").unwrap();
    store.set_config("proxyrack_api_key", "pr-key").unwrap();
    store.set_config("mysterium_email", "m@b.com").unwrap();
    store.set_config("mysterium_password", "mpw").unwrap();
    store
        .set_config("bytelixir_session_cookie", "sess")
        .unwrap();
    store
        .save_deployment("honeygain", "cid-1", "running")
        .unwrap();
    store
        .save_earning(&NewEarning {
            platform: "ocean",
            balance: 0.001,
            currency: "BTC",
            date: "2026-12-18",
            fx_rate_usd: None,
            source: "server",
            earned: None,
            payout_address: None,
        })
        .unwrap();
    store.with_connection(|conn| {
        // Stale worker
        conn.execute(
            "INSERT INTO workers (client_id, name, status, last_heartbeat, containers)
             VALUES ('w-stale', 'StaleBox', 'online', '2020-01-01 00:00:00', '[]')",
            [],
        )
        .unwrap();
        // Online worker with exited container
        let now_s = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
        conn.execute(
            "INSERT INTO workers (client_id, name, status, last_heartbeat, containers)
             VALUES ('w-ok', 'LiveBox', 'online', ?1, '[{\"slug\":\"earnapp\",\"status\":\"exited\"}]')",
            [now_s],
        )
        .unwrap();
        // Pending device link
        conn.execute(
            "INSERT INTO pending_device_links (slug, device_id, name, next_at)
             VALUES ('proxyrack', 'dev-99', 'Box', '2020-01-01 00:00:00')",
            [],
        )
        .unwrap();
        // Old raw activity row
        conn.execute(
            "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class, seen)
             VALUES (1, 'c1', 1000, 'out', 'tcp', '1.1.1.1', 443, 'public', 3)",
            [],
        )
        .unwrap();
        // Proxy with previous month's cap
        conn.execute(
            "INSERT INTO proxies (definition_encrypted, state)
             VALUES ('enc', '{\"cap_month\":\"2020-01\",\"bytes_used\":999}')",
            [],
        )
        .unwrap();
        // Enabled Mysterium claim
        conn.execute(
            "INSERT INTO claim_state (slug, auto_enabled) VALUES ('mysterium', 1)",
            [],
        )
        .unwrap();
    });

    let overrides = EndpointOverrides::new()
        .with_base("bytelixir", &base)
        .with_base("honeygain", &base)
        .with_base("proxyrack", &base)
        .with_base("mysterium", format!("{base}/api/v2"))
        .with_base("update_check_cashpilot", &base)
        .with_base("update_check_android", &base)
        .with_base("update_check_security", &base)
        .with_base("exchange_rates", &base);

    let server_jobs = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);

    // Run all 18 BEFORE_START startup steps.
    for &step in BEFORE_START {
        server_jobs.step(Step::Startup(step)).await.unwrap();
    }
    assert_eq!(server_jobs.health_snapshot().background_locale, "es");
    assert!(store.has_setup_token().unwrap());

    // Run all 19 interval jobs + ActivityPurge directly.
    let all_jobs = [
        Job::ExchangeRates,
        Job::Collect,
        Job::RetryDeviceLinks,
        Job::HealthCheck,
        Job::StaleWorkers,
        Job::WindowedSignals,
        Job::DataRetention,
        Job::RateBackfill,
        Job::ActivityHourly,
        Job::ActivityPurge,
        Job::IpChecksHourly,
        Job::DbVacuum,
        Job::UpdateCheck,
        Job::UpdateCheckAndroid,
        Job::UpdateCheckSecurity,
        Job::ProxyCapResets,
        Job::Obligations,
        Job::ImageUpdates,
        Job::ClaimsTick,
        Job::RestoreSweep,
    ];
    for job in all_jobs {
        let out = jobs::dispatch(&server_jobs, job).await;
        match job {
            Job::Collect => assert_eq!(
                out,
                Outcome::Collection {
                    configured: 4,
                    platforms_ok: 1,
                },
                "job collect failed"
            ),
            _ => assert_eq!(out, Outcome::Success, "job {} failed", job.id()),
        }
    }

    // Verify concrete side effects of the jobs:
    let snap = server_jobs.health_snapshot();
    assert_eq!(snap.exchange_rates_usd.get("BTC"), Some(&95000.0));
    assert_eq!(
        snap.latest_releases.get("cashpilot").map(String::as_str),
        Some("v4.0.0")
    );
    assert_eq!(
        snap.latest_releases.get("android").map(String::as_str),
        Some("v2.0.0")
    );
    assert!(snap.retention_warning.is_none());

    // `rate_backfill` priced the BTC reading; `collect` saved honeygain $15.25;
    // `retry_device_links` cleared the registered device; `stale_workers` marked w-stale offline;
    // `claims_tick` wrote claim_log; `proxy_cap_resets` zeroed bytes_used; `activity_hourly` rolled up & purged.
    assert!(store.list_unpriced_earnings(10).unwrap().is_empty());
    let hg_bal: f64 = store.with_connection(|c| {
        c.query_row(
            "SELECT balance FROM earnings WHERE platform = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(hg_bal, 15.25);
    assert!(
        store
            .list_due_device_links("2099-01-01")
            .unwrap()
            .is_empty()
    );
    let claim_count: i64 = store.with_connection(|c| {
        c.query_row(
            "SELECT count(*) FROM claim_log WHERE slug = 'mysterium' AND result = 'claimed'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(claim_count, 1);

    // Exercise the full scheduler driver with ServerStoreStamps, trigger collect_now, and shut down cleanly.
    let stamps = ServerStoreStamps::new(store);
    let cfg = SchedulerConfig {
        collection_interval_minutes: NonZeroU32::new(60).unwrap(),
        collection_timeout: Some(Duration::from_secs(30)),
        updates_enabled: true,
    };
    let (handle, owner) = driver(cfg, server_jobs, stamps, system_clock());
    let join = tokio::spawn(owner);
    let _ = tokio::time::timeout(Duration::from_secs(10), handle.collect_now())
        .await
        .expect("collect_now timed out");
    handle.shutdown();
    let report = tokio::time::timeout(Duration::from_secs(10), join)
        .await
        .expect("driver shutdown timed out")
        .unwrap();
    assert!(report.failed_steps.is_empty(), "{:?}", report.failed_steps);
}

#[tokio::test]
async fn data_retention_error_surfaces_to_health_warning_and_alerts() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    // Insert a malformed date into earnings so `account_history::retain` fails closed.
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source)
             VALUES ('broken', 1.0, 'USD', 'not-a-date', 'server')",
            [],
        )
        .unwrap();
    });
    let settings = ServerSettings::read(&Env::default()).into_result().unwrap();
    let server_jobs = ServerJobs::new(
        store,
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    let out = jobs::maintenance::run_data_retention(&server_jobs).await;
    assert_eq!(out, Outcome::Failed);
    let warning = server_jobs.health_snapshot().retention_warning;
    assert!(
        warning.is_some(),
        "expected retention_warning in RuntimeHealth"
    );
}
