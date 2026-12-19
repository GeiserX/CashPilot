use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Json, Router,
    routing::{get, post},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::{Config as SchedulerConfig, Job, Outcome, StartupStep};
use cashpilot_scheduler_runtime::{Jobs, Stamp, Stamps, Step, driver_with_steps, system_clock};
use cashpilot_server_jobs::{
    IMPLEMENTED_JOBS, IMPLEMENTED_STARTUP_STEPS, ServerJobs, ServerStoreStamps, jobs,
};
use cashpilot_store_server::{NewEarning, OpenOptions, SETUP_TOKEN_LOG_MARKER, ServerStore};
use chrono::Utc;
use rusqlite::Connection;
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
async fn setup_token_generates_urlsafe_24_and_logs_marker_when_no_users_and_no_umbrel_token() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );

    assert!(
        srv.step(Step::Startup(StartupStep::SetupIfNoUsers))
            .await
            .is_ok()
    );
    let snap = srv.health_snapshot();
    let tok = snap.setup_token.expect("setup token must be generated");
    assert_eq!(
        tok.len(),
        32,
        "secrets.token_urlsafe(24) is 32 base64url chars"
    );
    assert!(
        tok.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
    let log_line = snap.setup_token_log.expect("log line must be recorded");
    assert!(log_line.contains(SETUP_TOKEN_LOG_MARKER));
    assert!(log_line.contains(&tok));
    assert!(store.has_setup_token().unwrap());

    // Running SetupIfNoUsers again reuses the same persisted token.
    assert!(
        srv.step(Step::Startup(StartupStep::SetupIfNoUsers))
            .await
            .is_ok()
    );
    assert_eq!(
        srv.health_snapshot().setup_token.as_deref(),
        Some(tok.as_str())
    );
}

#[tokio::test]
async fn cut_jobs_and_cut_startup_steps_are_not_registered_and_never_return_success() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );

    // Every cut job must return Outcome::Failed (never Success) if dispatched directly.
    for cut_job in [
        Job::ActivityHourly,
        Job::RetryDeviceLinks,
        Job::HealthCheck,
        Job::StaleWorkers,
        Job::WindowedSignals,
        Job::IpChecksHourly,
        Job::UpdateCheck,
        Job::UpdateCheckAndroid,
        Job::UpdateCheckSecurity,
        Job::ProxyCapResets,
        Job::Obligations,
        Job::ExchangeRates,
        Job::ImageUpdates,
        Job::RestoreSweep,
    ] {
        assert!(!IMPLEMENTED_JOBS.contains(&cut_job));
        assert_eq!(
            jobs::dispatch(&srv, cut_job).await,
            Outcome::Failed,
            "cut job {cut_job:?} must never return Success"
        );
    }

    // Cut startup steps must return Err(Failed), never Ok(()).
    for cut_step in [
        StartupStep::CheckCaptcha,
        StartupStep::LoadCatalog,
        StartupStep::BackfillIdentities,
        StartupStep::RestoreSweep,
    ] {
        assert!(!IMPLEMENTED_STARTUP_STEPS.contains(&cut_step));
        assert!(
            srv.step(Step::Startup(cut_step)).await.is_err(),
            "cut startup step {cut_step:?} must not silently succeed"
        );
    }

    // Driver configured with IMPLEMENTED_JOBS only registers implemented timers.
    let stamps = ServerStoreStamps::new(store);
    let sched_cfg = SchedulerConfig {
        collection_interval_minutes: NonZeroU32::new(60).unwrap(),
        collection_timeout: None,
        updates_enabled: false,
        enabled_jobs: Some(IMPLEMENTED_JOBS),
    };
    let (handle, owner) = driver_with_steps(
        sched_cfg,
        IMPLEMENTED_STARTUP_STEPS,
        srv,
        stamps,
        system_clock(),
    );
    let task = tokio::spawn(owner);
    let snap = handle.snapshot().await.unwrap();
    for job in snap.next_at.keys() {
        assert!(
            IMPLEMENTED_JOBS.contains(job),
            "cut job {job:?} was registered in scheduler!"
        );
    }
    handle.shutdown();
    let report = task.await.unwrap();
    assert!(report.failed_steps.is_empty());
}

#[tokio::test]
async fn activity_purge_deletes_old_raw_and_orphans_without_double_counting_hourly() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let now_ts = Utc::now().timestamp();

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, client_id, name, status) VALUES (1, 'live', 'Live', 'online')",
            [],
        )
        .unwrap();
        // Live worker: 1 old raw row (>24h), 1 recent raw row (<24h), 1 existing hourly row (sightings=5).
        conn.execute(
            "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class, seen)
             VALUES (1, 'earnapp', ?1, 'out', 'tcp', '1.1.1.1', 443, 'public', 7)",
            [now_ts - 90_000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class, seen)
             VALUES (1, 'earnapp', ?1, 'out', 'tcp', '8.8.8.8', 443, 'public', 3)",
            [now_ts - 600],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_hourly (worker_id, container, hour, dim, value, sightings)
             VALUES (1, 'earnapp', ?1, 'class', 'public', 5)",
            [(now_ts - 90_000) / 3600 * 3600],
        )
        .unwrap();
        // Removed worker (id=999 not in workers): rows in all 3 activity tables must be deleted.
        conn.execute(
            "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class, seen)
             VALUES (999, 'earnapp', ?1, 'out', 'tcp', '9.9.9.9', 443, 'public', 1)",
            [now_ts - 60],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_samples (worker_id, container, window_end, status)
             VALUES (999, 'earnapp', ?1, 'ok')",
            [now_ts - 60],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_hourly (worker_id, container, hour, dim, value, sightings)
             VALUES (999, 'earnapp', ?1, 'class', 'public', 4)",
            [now_ts / 3600 * 3600],
        )
        .unwrap();
    });

    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    assert_eq!(
        jobs::dispatch(&srv, Job::ActivityPurge).await,
        Outcome::Success
    );

    store.with_connection(|conn| {
        let raw_live: i64 = conn
            .query_row(
                "SELECT count(*) FROM activity_dest_raw WHERE worker_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            raw_live, 1,
            "only recent raw row must remain for live worker"
        );
        let hourly_sightings: i64 = conn
            .query_row(
                "SELECT sightings FROM activity_hourly WHERE worker_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            hourly_sightings, 5,
            "activity_hourly must NOT be double-counted"
        );
        let orphan_raw: i64 = conn
            .query_row(
                "SELECT count(*) FROM activity_dest_raw WHERE worker_id = 999",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let orphan_samples: i64 = conn
            .query_row(
                "SELECT count(*) FROM activity_samples WHERE worker_id = 999",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let orphan_hourly: i64 = conn
            .query_row(
                "SELECT count(*) FROM activity_hourly WHERE worker_id = 999",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((orphan_raw, orphan_samples, orphan_hourly), (0, 0, 0));
    });
}

#[tokio::test]
async fn rate_backfill_uses_each_days_midnight_price_and_never_todays_price() {
    let today = Utc::now().date_naive();
    let day_a = (today - chrono::Duration::days(10))
        .format("%Y-%m-%d")
        .to_string();
    let day_b = (today - chrono::Duration::days(5))
        .format("%Y-%m-%d")
        .to_string();
    let day_missing = (today - chrono::Duration::days(2))
        .format("%Y-%m-%d")
        .to_string();
    let ts_a = (today - chrono::Duration::days(10))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis();
    let ts_b = (today - chrono::Duration::days(5))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis();
    // Non-midnight trailing "now" point for day_missing (must be ignored!).
    let ts_non_midnight = (today - chrono::Duration::days(2))
        .and_hms_opt(13, 45, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis();

    let router = Router::new().route(
        "/api/v3/coins/bitcoin/market_chart",
        get(move || async move {
            Json(json!({
                "prices": [
                    [ts_a, 80000.0],
                    [ts_b, 92000.0],
                    [ts_non_midnight, 99999.0]
                ]
            }))
        }),
    );
    let base = spawn_mock(router).await;
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    for (d, bal) in [(&day_a, 0.01), (&day_b, 0.02), (&day_missing, 0.03)] {
        store
            .save_earning(&NewEarning {
                platform: "ocean",
                balance: bal,
                currency: "BTC",
                date: d,
                fx_rate_usd: None,
                source: "server",
                earned: None,
                payout_address: None,
            })
            .unwrap();
    }

    let overrides = EndpointOverrides::new().with_base("exchange_rates", &base);
    let srv = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);
    assert_eq!(
        jobs::dispatch(&srv, Job::RateBackfill).await,
        Outcome::Success
    );

    store.with_connection(|conn| {
        let rate_a: Option<f64> = conn
            .query_row(
                "SELECT fx_rate_usd FROM earnings WHERE date = ?1",
                [&day_a],
                |r| r.get(0),
            )
            .unwrap();
        let rate_b: Option<f64> = conn
            .query_row(
                "SELECT fx_rate_usd FROM earnings WHERE date = ?1",
                [&day_b],
                |r| r.get(0),
            )
            .unwrap();
        let rate_missing: Option<f64> = conn
            .query_row(
                "SELECT fx_rate_usd FROM earnings WHERE date = ?1",
                [&day_missing],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rate_a, Some(80000.0));
        assert_eq!(rate_b, Some(92000.0));
        assert_eq!(
            rate_missing, None,
            "non-midnight point must not fill historic day"
        );
    });
}

#[tokio::test]
async fn collect_builds_context_stores_node_figures_and_clears_alerts_on_recovery() {
    let router = Router::new()
        .route(
            "/api/v2/auth/login",
            post(|| async { Json(json!({"accessToken": "m-acc", "refreshToken": "m-ref"})) }),
        )
        .route(
            "/api/v2/node",
            get(|| async {
                Json(json!({
                    "nodes": [{
                        "identity": "0xnode1",
                        "nodeStatus": {"online": true},
                        "lifetimeEarnings": {
                            "totalEther": "12.0",
                            "settledEther": "9.0",
                            "unsettledEther": "3.0"
                        }
                    }]
                }))
            }),
        );
    let base = spawn_mock(router).await;
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    store.set_config("mysterium_email", "m@b.com").unwrap();
    store.set_config("mysterium_password", "mpw").unwrap();
    store
        .save_deployment("mysterium", "cid-m", "running")
        .unwrap();
    // Seed prior node reading (Context.node_readings) AND a prior collector alert to verify recovery clears it.
    store
        .record_node_figures(
            "mysterium",
            &[json!({"node": "0xnode1", "balance": 2.0, "lifetime": 10.0})],
            "MYST",
        )
        .unwrap();
    store
        .record_alert(
            "collector",
            "mysterium",
            "Old transient error",
            Some("transient"),
            None,
        )
        .unwrap();
    assert_eq!(store.list_alerts_by_kind("collector", 5).unwrap().len(), 1);

    let overrides = EndpointOverrides::new().with_base("mysterium", format!("{base}/api/v2"));
    let srv = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);
    let out = jobs::dispatch(&srv, Job::Collect).await;
    assert_eq!(
        out,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 1
        }
    );
    // Collector alert cleared on recovery.
    assert!(
        store
            .list_alerts_by_kind("collector", 5)
            .unwrap()
            .is_empty()
    );
    // Context.node_readings was populated from store and saved to earnings
    // (with Context::default(), mysterium would have returned State::Error(Unread)).
    assert_eq!(store.latest_balance("mysterium").unwrap(), Some(2.0));
    let nodes = store.list_node_readings("mysterium").unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["balance"].as_f64(), Some(2.0));
}

#[tokio::test]
async fn claims_tick_honours_next_attempt_at_post_limit_failures_and_paused() {
    let claim_hits = Arc::new(AtomicUsize::new(0));
    let ch = Arc::clone(&claim_hits);
    let router = Router::new()
        .route(
            "/api/v2/auth/login",
            post(|| async { Json(json!({"accessToken": "tok", "refreshToken": "ref"})) }),
        )
        .route(
            "/api/v2/reward-program/reward",
            get(|| async { Json(json!({"status": "awarded", "amount": 0.5})) }),
        )
        .route(
            "/api/v2/reward-program/reward/claim",
            post(move || {
                let h = Arc::clone(&ch);
                async move {
                    h.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"txHash": "0x1234"}))
                }
            }),
        );
    let base = spawn_mock(router).await;
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    store.set_config("mysterium_email", "m@b.com").unwrap();
    store.set_config("mysterium_password", "mpw").unwrap();

    let now = Utc::now();
    let future_attempt = (now + chrono::Duration::hours(2)).to_rfc3339();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO claim_state (slug, auto_enabled, next_attempt_at)
             VALUES ('mysterium', 1, ?1)",
            [&future_attempt],
        )
        .unwrap();
    });

    let overrides = EndpointOverrides::new().with_base("mysterium", format!("{base}/api/v2"));
    let srv = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);

    // 1. Future next_attempt_at -> must skip without calling provider.
    assert_eq!(
        jobs::ops::run_claims_tick_at(&srv, now).await,
        Outcome::Success
    );
    assert_eq!(claim_hits.load(Ordering::SeqCst), 0);

    // 2. posts >= MAX_POSTS_PER_WINDOW (3) in current window -> must pause("failures") without calling provider.
    let win_key = chrono::TimeZone::with_ymd_and_hms(
        &Utc,
        chrono::Datelike::year(&now),
        chrono::Datelike::month(&now),
        1,
        0,
        0,
        0,
    )
    .single()
    .unwrap()
    .to_rfc3339();
    store.with_connection(|conn| {
        conn.execute(
            "UPDATE claim_state SET next_attempt_at = NULL, posts = 3, posts_window = ?1 WHERE slug = 'mysterium'",
            [&win_key],
        )
        .unwrap();
    });
    assert_eq!(
        jobs::ops::run_claims_tick_at(&srv, now).await,
        Outcome::Success
    );
    assert_eq!(claim_hits.load(Ordering::SeqCst), 0);
    let st = store.list_enabled_claims().unwrap();
    assert_eq!(st[0].paused.as_deref(), Some("failures"));

    // 3. Unpause & reset posts=0 -> claims via /reward-program/reward/claim and records claim_log.
    store.with_connection(|conn| {
        conn.execute(
            "UPDATE claim_state SET paused = NULL, posts = 0, failures = 0 WHERE slug = 'mysterium'",
            [],
        )
        .unwrap();
    });
    assert_eq!(
        jobs::ops::run_claims_tick_at(&srv, now).await,
        Outcome::Success
    );
    assert_eq!(claim_hits.load(Ordering::SeqCst), 1);
    store.with_connection(|conn| {
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM claim_log WHERE slug = 'mysterium' AND result = 'claimed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    });
}

#[tokio::test]
async fn data_retention_purges_other_tables_node_earnings_clears_alert_and_restores_busy_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Set a distinctive busy_timeout so we can assert it is restored afterwards.
    store.with_connection(|conn| {
        conn.busy_timeout(Duration::from_millis(12_345)).unwrap();
    });

    // Seed an expired platform + kept platform, node_earnings for both, and all _purge_other_expired tables.
    let now_ts = Utc::now().timestamp();
    let old_claim_at = (Utc::now() - chrono::Duration::days(450)).to_rfc3339();
    let new_claim_at = (Utc::now() - chrono::Duration::days(5)).to_rfc3339();
    store.with_connection(|conn| {
        // Expired platform ("oldplat") vs kept platform ("keepplat")
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source) VALUES ('oldplat', 1.0, 'USD', '2020-01-01', 'server')",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source) VALUES ('keepplat', 2.0, 'USD', date('now'), 'server')",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency)
             VALUES ('oldplat', 'n1', 1.0, 1.0, 0.0, 'MYST'), ('keepplat', 'n2', 2.0, 2.0, 0.0, 'MYST')",
            [],
        ).unwrap();
        // health_events: 1 lifecycle >400d (gone), 1 check_ok >95d (gone), 1 lifecycle 120d (kept), 1 check_ok 10d (kept)
        conn.execute(
            "INSERT INTO health_events (slug, event, detail, created_at) VALUES
             ('a', 'restart', 'old', datetime('now', '-450 days')),
             ('a', 'check_ok', 'old-sample', datetime('now', '-120 days')),
             ('a', 'restart', 'kept-lifecycle', datetime('now', '-120 days')),
             ('a', 'check_ok', 'kept-sample', datetime('now', '-10 days'))",
            [],
        ).unwrap();
        // alerts: 1 old >400d (gone), 1 retention alert (cleared on success), 1 recent collector alert (kept)
        conn.execute(
            "INSERT INTO alerts (kind, subject, message, created_at) VALUES
             ('collector', 'old', 'stale', datetime('now', '-450 days')),
             ('retention', 'earnings', 'previous failure', datetime('now', '-1 days')),
             ('collector', 'recent', 'active', datetime('now', '-1 days'))",
            [],
        ).unwrap();
        // usage_hourly (>35d gone, recent kept) & usage_counters (>1d gone, recent kept)
        conn.execute(
            "INSERT INTO usage_hourly (worker_id, container, hour, slug, rx_bytes, tx_bytes) VALUES
             (1, 'c', ?1, 'earnapp', 10, 10), (1, 'c', ?2, 'earnapp', 20, 20)",
            [now_ts - 40 * 86_400, now_ts - 86_400],
        ).unwrap();
        conn.execute(
            "INSERT INTO usage_counters (worker_id, container_id, seen_at, rx_bytes, tx_bytes) VALUES
             (1, 'old', ?1, 1, 1), (1, 'new', ?2, 2, 2)",
            [(now_ts - 2 * 86_400) as f64, (now_ts - 60) as f64],
        ).unwrap();
        // activity_samples & activity_hourly (>35d gone, recent kept)
        conn.execute(
            "INSERT INTO activity_samples (worker_id, container, window_end, status) VALUES
             (1, 'c', ?1, 'ok'), (1, 'c', ?2, 'ok')",
            [now_ts - 40 * 86_400, now_ts - 86_400],
        ).unwrap();
        conn.execute(
            "INSERT INTO activity_hourly (worker_id, container, hour, dim, value, sightings) VALUES
             (1, 'c', ?1, 'class', 'public', 1), (1, 'c', ?2, 'class', 'public', 2)",
            [now_ts - 40 * 86_400, now_ts - 86_400],
        ).unwrap();
        // audit_events (>400d gone, recent kept)
        conn.execute(
            "INSERT INTO audit_events (actor, action, outcome, created_at) VALUES
             ('u', 'old', 'ok', datetime('now', '-450 days')), ('u', 'new', 'ok', datetime('now', '-5 days'))",
            [],
        ).unwrap();
        // claim_log (>400d gone, recent kept)
        conn.execute(
            "INSERT INTO claim_log (slug, at, trigger, result) VALUES
             ('mysterium', ?1, 'auto', 'claimed'), ('mysterium', ?2, 'auto', 'claimed')",
            [&old_claim_at, &new_claim_at],
        ).unwrap();
    });

    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    assert_eq!(
        jobs::dispatch(&srv, Job::DataRetention).await,
        Outcome::Success
    );

    store.with_connection(|conn| {
        let busy_ms: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            busy_ms, 12_345,
            "busy_timeout must be restored after retention"
        );

        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            count("SELECT count(*) FROM earnings WHERE platform = 'oldplat'"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM earnings WHERE platform = 'keepplat'"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM node_earnings WHERE platform = 'oldplat'"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM node_earnings WHERE platform = 'keepplat'"),
            1
        );
        assert_eq!(count("SELECT count(*) FROM health_events"), 2);
        assert_eq!(
            count("SELECT count(*) FROM alerts WHERE kind = 'retention'"),
            0
        );
        assert_eq!(count("SELECT count(*) FROM alerts"), 1);
        assert_eq!(count("SELECT count(*) FROM usage_hourly"), 1);
        assert_eq!(count("SELECT count(*) FROM usage_counters"), 1);
        assert_eq!(count("SELECT count(*) FROM activity_samples"), 1);
        assert_eq!(count("SELECT count(*) FROM activity_hourly"), 1);
        assert_eq!(count("SELECT count(*) FROM audit_events"), 1);
        assert_eq!(count("SELECT count(*) FROM claim_log"), 1);
    });
}

/// Gate 3: opens a SQLite database constructed from the 3.x DDL (`app/database.py` schema)
/// with 3.x-shaped rows, runs `data_retention` and `record_alert`/`clear_alerts` dedupe,
/// and verifies every row.
#[tokio::test]
async fn three_x_schema_sqlite_database_retention_and_alerts_dedupe() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("cashpilot.db");

    // Build the SQLite database directly from the 3.x schema DDL (`app/database.py` / `schema.sql`).
    {
        let conn = Connection::open(&db_path).unwrap();
        let ddl = include_str!("../../store-server/src/schema.sql");
        conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        conn.execute_batch(ddl).unwrap();
        conn.execute_batch("PRAGMA user_version = 6;").unwrap();

        let now_ts = Utc::now().timestamp();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, created_at) VALUES
             ('legacy_old', 5.0, 'USD', '2020-06-01', 'server', '2020-06-01 00:00:00'),
             ('legacy_live', 15.0, 'USD', date('now'), 'server', datetime('now'))",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency) VALUES
             ('legacy_old', '0xold', 5.0, 5.0, 0.0, 'MYST'),
             ('legacy_live', '0xlive', 15.0, 15.0, 0.0, 'MYST')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO health_events (slug, event, detail, created_at) VALUES
             ('legacy_old', 'check_down', 'expired-check', datetime('now', '-100 days')),
             ('legacy_live', 'restart', 'kept-event', datetime('now', '-100 days'))",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO usage_hourly (worker_id, container, hour, slug, rx_bytes, tx_bytes) VALUES
             (1, 'c', ?1, 'earnapp', 100, 100), (1, 'c', ?2, 'earnapp', 200, 200)",
            [now_ts - 40 * 86_400, now_ts - 3600],
        )
        .unwrap();
    }

    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );

    // Run retention on the 3.x-built database.
    assert_eq!(
        jobs::dispatch(&srv, Job::DataRetention).await,
        Outcome::Success
    );
    store.with_connection(|conn| {
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            count("SELECT count(*) FROM earnings WHERE platform = 'legacy_old'"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM node_earnings WHERE platform = 'legacy_old'"),
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM earnings WHERE platform = 'legacy_live'"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM node_earnings WHERE platform = 'legacy_live'"),
            1
        );
        assert_eq!(count("SELECT count(*) FROM health_events"), 1);
        assert_eq!(count("SELECT count(*) FROM usage_hourly"), 1);
    });

    // Run alerts cooldown dedupe + recovery clear on the 3.x-built database.
    let id1 = store
        .record_alert(
            "collector",
            "grass",
            "429 rate limit",
            Some("transient"),
            None,
        )
        .unwrap();
    assert!(id1.is_some());
    let id2 = store
        .record_alert("collector", "grass", "401 expired", Some("auth"), None)
        .unwrap();
    assert_eq!(
        id2, None,
        "second alert within 24h cooldown must be deduped"
    );
    let rows = store.list_alerts_by_kind("collector", 10).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].category.as_deref(), Some("auth"));
    assert_eq!(rows[0].message, "401 expired");

    assert_eq!(
        store
            .clear_alerts(Some("collector"), Some("grass"))
            .unwrap(),
        1
    );
    let id3 = store
        .record_alert("collector", "grass", "Fresh error", Some("transient"), None)
        .unwrap();
    assert!(
        id3.is_some(),
        "alert after clear_alerts recovery must insert new row"
    );
}
