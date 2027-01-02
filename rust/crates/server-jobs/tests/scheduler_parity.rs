use std::num::NonZeroU32;
use std::time::Duration;

use axum::{
    Json, Router,
    response::IntoResponse,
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
use chrono::{NaiveDate, Utc};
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
async fn setup_token_generates_urlsafe_24_and_logs_marker_matching_3x() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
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

    // Finding 12: Umbrel-seeded token is also announced on boot while zero users exist (app/main.py:3876-3882).
    let dir_u = tempfile::tempdir().unwrap();
    let env_u = Env::from_pairs([
        ("CASHPILOT_DATA_DIR", dir_u.path().to_str().unwrap()),
        ("CASHPILOT_UMBREL_SETUP_TOKEN", "umbrel-seed-token-abc"),
    ]);
    let settings_u = ServerSettings::read(&env_u).into_result().unwrap();
    let (store_u, _) = ServerStore::open(dir_u.path(), OpenOptions::default()).unwrap();
    let srv_u = ServerJobs::new(
        store_u,
        settings_u,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    assert!(
        srv_u
            .step(Step::Startup(StartupStep::SetupIfNoUsers))
            .await
            .is_ok()
    );
    let snap_u = srv_u.health_snapshot();
    assert_eq!(snap_u.setup_token.as_deref(), Some("umbrel-seed-token-abc"));
    assert!(
        snap_u.setup_token_log.as_deref().is_some_and(
            |l| l.contains(SETUP_TOKEN_LOG_MARKER) && l.contains("umbrel-seed-token-abc")
        )
    );
}

#[tokio::test]
async fn cut_jobs_and_cut_startup_steps_are_not_registered_and_never_return_success() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
    );

    assert!(IMPLEMENTED_JOBS.contains(&Job::ExchangeRates));
    for ported_job in [
        Job::RetryDeviceLinks,
        Job::HealthCheck,
        Job::StaleWorkers,
        Job::WindowedSignals,
        Job::ActivityHourly,
        Job::IpChecksHourly,
        Job::UpdateCheck,
        Job::UpdateCheckAndroid,
        Job::UpdateCheckSecurity,
        Job::ProxyCapResets,
        Job::Obligations,
    ] {
        assert!(IMPLEMENTED_JOBS.contains(&ported_job));
    }

    assert!(IMPLEMENTED_JOBS.contains(&Job::RestoreSweep));
    assert!(IMPLEMENTED_STARTUP_STEPS.contains(&StartupStep::RestoreSweep));

    // StartupStep::RestoreSweep and Job::RestoreSweep delete orphan files without following symlinks.
    let uploads_dir = dir.path().join("restore-uploads");
    std::fs::create_dir_all(&uploads_dir).unwrap();
    let orphan = uploads_dir.join("orphan-before-restart");
    std::fs::write(&orphan, b"stale").unwrap();
    let outside = dir.path().join("outside-keep.txt");
    std::fs::write(&outside, b"keep").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, uploads_dir.join("link-out")).unwrap();

    assert!(
        srv.step(Step::Startup(StartupStep::RestoreSweep))
            .await
            .is_ok()
    );
    assert!(!orphan.exists());
    #[cfg(unix)]
    assert!(!uploads_dir.join("link-out").exists());
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");

    std::fs::write(&orphan, b"stale2").unwrap();
    assert_eq!(
        jobs::dispatch(&srv, Job::RestoreSweep).await,
        Outcome::Success
    );
    assert!(!orphan.exists());

    // Cut startup steps must return Err(Failed), never Ok(()).
    for cut_step in [StartupStep::CheckCaptcha, StartupStep::LoadCatalog] {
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

    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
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
                account_id: None,
                collector: false,
                account: None,
            })
            .unwrap();
    }

    let overrides = EndpointOverrides::new()
        .with_base("exchange_rates", &base)
        .with_base("exchange_rates_fiat", &base);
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
    // Seed prior node_earnings AND a prior collector alert.
    // Because worker `/api/node-earnings` reads (`_attach_node_readings` / `_read_node_figures`)
    // are CARRIED, collect MUST pass `node_readings: None` and NOT feed stored `node_earnings`
    // back as a live reading; Mysterium therefore returns Unread and keeps the collector alert.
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
            platforms_ok: 0
        },
        "mysterium must return Unread when no worker node readings are provided"
    );
    // Collector alert is kept (not cleared) because Mysterium returned an Unread error.
    let alerts = store.list_alerts_by_kind("collector", 5).unwrap();
    assert_eq!(alerts.len(), 1, "collector alert must be kept on Unread");
    assert_eq!(alerts[0].subject, "mysterium");
    assert_eq!(
        alerts[0].category, None,
        "Unread error refreshes alert category to None"
    );
    // No earnings row written from stale stored node_earnings.
    assert_eq!(store.latest_balance("mysterium").unwrap(), None);
}

#[tokio::test]
async fn collect_discards_reading_when_account_changes_during_collection() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    store
        .set_config("honeygain_email", "alice@example.com")
        .unwrap();
    store.set_config("honeygain_password", "pw1").unwrap();
    store
        .save_deployment("honeygain", "cid-hg", "running")
        .unwrap();

    let store_in_handler = store.clone();
    let router = Router::new()
        .route(
            "/api/v1/users/tokens",
            post(|| async { Json(json!({"data": {"access_token": "tok-1"}})) }),
        )
        .route(
            "/api/v1/users/balances",
            get(move || {
                let s = store_in_handler.clone();
                async move {
                    // Simulate the user switching accounts mid-collection.
                    s.set_config("honeygain_email", "bob@example.com").unwrap();
                    Json(json!({"data": {"payout": {"usd_cents": 1234}}}))
                }
            }),
        );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("honeygain", &base);
    let srv = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);

    let out = jobs::dispatch(&srv, Job::Collect).await;
    assert_eq!(
        out,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 0
        },
        "stale reading after account change must be discarded"
    );
    store.with_connection(|conn| {
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM earnings WHERE platform = 'honeygain'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            count, 0,
            "discarded reading must not be written to earnings"
        );
    });
}

#[tokio::test]
async fn hourly_privacy_purge_is_scheduled_and_purges_activity_and_ip_checks() {
    assert!(IMPLEMENTED_JOBS.contains(&Job::PrivacyPurge));

    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    let now_ts = 1_766_000_000_i64;
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, client_id, name, url, status, system_info)
             VALUES (1, 'c1', 'box1', 'http://box1', 'online', '{\"egress_ip\":\"81.61.1.9\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class)
             VALUES (1, 'c', ?1, 'out', 'tcp', '1.1.1.1', 443, 'web'),
                    (1, 'c', ?2, 'out', 'tcp', '8.8.8.8', 443, 'web')",
            rusqlite::params![now_ts - 86_401, now_ts - 10],
        )
        .unwrap();
    });

    let cache_path = dir.path().join("ipq-cache.sqlite");
    {
        let conn = Connection::open(&cache_path).unwrap();
        let old = (now_ts - 31 * 86_400) as f64;
        conn.execute_batch(
            "CREATE TABLE answers (ip TEXT NOT NULL, source TEXT NOT NULL, data TEXT, at REAL NOT NULL,
                 ok INTEGER NOT NULL, fails INTEGER NOT NULL DEFAULT 0, next_at REAL NOT NULL,
                 PRIMARY KEY (ip, source));
             CREATE TABLE seen (ip TEXT PRIMARY KEY, at REAL NOT NULL);
             CREATE TABLE budget (source TEXT PRIMARY KEY, day TEXT NOT NULL, used INTEGER NOT NULL,
                 paused_until REAL NOT NULL DEFAULT 0);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO seen(ip, at) VALUES ('81.61.1.9', ?1), ('93.184.216.34', ?1)",
            [old],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers(ip, source, data, at, ok, fails, next_at)
             VALUES ('81.61.1.9', 's1', '{}', ?1, 1, 0, ?1),
                    ('93.184.216.34', 's1', '{}', ?1, 1, 0, ?1)",
            [old],
        )
        .unwrap();
    }

    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
    );
    assert_eq!(
        jobs::network::run_privacy_purge_at(&srv, now_ts).await,
        Outcome::Success
    );

    store.with_connection(|conn| {
        let ips: Vec<String> = conn
            .prepare("SELECT ip FROM activity_dest_raw ORDER BY ip")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(ips, vec!["8.8.8.8"]);
    });
    let cache_conn = Connection::open(&cache_path).unwrap();
    let cached_ips: Vec<String> = cache_conn
        .prepare("SELECT ip FROM answers ORDER BY ip")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(cached_ips, vec!["81.61.1.9"]);

    // Verify the scheduler actually registers an hourly timer for PrivacyPurge.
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
    let owner_task = tokio::spawn(owner);
    let snap = handle.snapshot().await.unwrap();
    assert!(
        snap.next_at.contains_key(&Job::PrivacyPurge),
        "PrivacyPurge must have an active hourly timer"
    );
    assert!(snap.next_at.contains_key(&Job::RestoreSweep));
    handle.shutdown();
    let _ = owner_task.await.unwrap();
}

#[tokio::test]
async fn track_configured_services_skips_import_waiting_and_unknown_slugs_and_surfaces_errors() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    // Configure two valid collectors: honeygain (should be tracked) and earnapp (marked import-waiting).
    store.set_config("honeygain_email", "a@b.com").unwrap();
    store.set_config("honeygain_password", "pw").unwrap();
    store.set_config("earnapp_cookie", "sess=1").unwrap();
    store.set_config("_import_waiting:earnapp", "1").unwrap();

    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
    );
    assert!(
        srv.step(Step::Startup(StartupStep::TrackConfiguredServices))
            .await
            .is_ok()
    );
    let deps: Vec<String> = store
        .list_deployments()
        .unwrap()
        .into_iter()
        .map(|d| d.slug)
        .collect();
    assert!(deps.contains(&"honeygain".to_owned()));
    assert!(
        !deps.contains(&"earnapp".to_owned()),
        "import-waiting slug must be skipped"
    );

    // Empty catalog -> slugs not in catalog must be skipped.
    let dir2 = tempfile::tempdir().unwrap();
    let env2 = Env::from_pairs([("CASHPILOT_DATA_DIR", dir2.path().to_str().unwrap())]);
    let settings2 = ServerSettings::read(&env2).into_result().unwrap();
    let (store2, _) = ServerStore::open(dir2.path(), OpenOptions::default()).unwrap();
    store2.set_config("honeygain_email", "a@b.com").unwrap();
    store2.set_config("honeygain_password", "pw").unwrap();
    let srv2 = ServerJobs::new(
        store2.clone(),
        settings2,
        HttpClient::default(),
        EndpointOverrides::new(),
    )
    .with_catalog(cashpilot_catalog::Catalog::default());
    assert!(
        srv2.step(Step::Startup(StartupStep::TrackConfiguredServices))
            .await
            .is_ok()
    );
    assert!(
        store2.list_deployments().unwrap().is_empty(),
        "slug absent from catalog must be skipped"
    );

    // Store error is logged and never blocks startup (`app/main.py:_track_fully_configured_services`).
    store2.with_connection(|conn| {
        conn.execute("DROP TABLE config", []).unwrap();
    });
    assert!(
        srv2.step(Step::Startup(StartupStep::TrackConfiguredServices))
            .await
            .is_ok(),
        "TrackConfiguredServices must log store errors and allow startup to continue"
    );
}

#[tokio::test]
async fn retention_alert_uses_null_category_i18n_key_and_preserves_warning_on_budget_or_generic_error()
 {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
    );

    // Seed an existing retention_warning, then trigger a 0-second budget failure (generic SQLITE_INTERRUPT).
    {
        let mut h = srv.health.lock().unwrap();
        h.retention_warning = Some("prior-warning".to_owned());
    }
    let out =
        jobs::maintenance::run_data_retention_with_cutoff_and_budget(&srv, 20_000, Duration::ZERO)
            .await;
    assert_eq!(out, Outcome::Failed);
    assert_eq!(
        srv.health_snapshot().retention_warning.as_deref(),
        Some("prior-warning"),
        "budget overrun must not overwrite an earlier retention_warning"
    );

    // Trigger WouldChangeReport via a trigger that makes retention leave a row behind or change report,
    // and verify the stored retention alert has category = NULL and uses the alert.retention i18n template.
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, created_at)
             VALUES ('badplat', 10.0, 'USD', '2020-01-01', 'server', '2020-01-01 00:00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TRIGGER keep_badplat_row AFTER DELETE ON earnings
             WHEN OLD.platform = 'badplat'
             BEGIN
                 INSERT INTO earnings (platform, balance, currency, date, source)
                 VALUES (OLD.platform, OLD.balance, OLD.currency, OLD.date, OLD.source);
             END;",
            [],
        )
        .unwrap();
    });
    let out2 = jobs::maintenance::run_data_retention_with_cutoff(&srv, 20_000).await;
    assert_eq!(out2, Outcome::Failed);
    let alerts = store.list_alerts_by_kind("retention", 5).unwrap();
    assert_eq!(alerts.len(), 1);
    assert_eq!(
        alerts[0].category, None,
        "retention alert category must be NULL (3.x parity)"
    );
    assert!(
        alerts[0].message.contains("badplat") && alerts[0].message.contains("Nothing was deleted"),
        "retention alert must use alert.retention i18n template, got: {}",
        alerts[0].message
    );
}

#[tokio::test]
async fn retention_alert_uses_owner_locale_and_includes_changed_day() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, created_at) VALUES
             ('oldplat', 1.0, 'USD', '2020-01-01', 'server', '2020-01-01 00:00:00'),
             ('keepplat', 10.0, 'USD', '2026-06-15', 'server', '2026-06-15 00:00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "CREATE TRIGGER sabotage_keepplat AFTER DELETE ON earnings
             WHEN OLD.platform = 'oldplat'
             BEGIN
                 UPDATE earnings SET balance = 99.0 WHERE platform = 'keepplat' AND date = '2026-06-15';
             END;",
            [],
        )
        .unwrap();
    });

    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
    );
    srv.health.lock().unwrap().background_locale = "es".to_owned();

    let out = jobs::maintenance::run_data_retention_with_cutoff(&srv, 20_000).await;
    assert_eq!(out, Outcome::Failed);
    let alerts = store.list_alerts_by_kind("retention", 5).unwrap();
    assert_eq!(alerts.len(), 1);
    let msg = &alerts[0].message;
    assert!(
        !msg.contains("Data retention stopped"),
        "expected Spanish retention alert, got English: {msg}"
    );
    assert!(
        msg.contains("2026-06-15"),
        "expected changed day 2026-06-15 in retention alert, got: {msg}"
    );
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
            "INSERT INTO earnings (platform, balance, currency, date, source, created_at) VALUES ('oldplat', 1.0, 'USD', '2020-01-01', 'server', '2020-01-01 00:00:00')",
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

    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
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

const EMPTY_V22: &str = include_str!("../../store-server/tests/fixtures/empty_v22.sql");

fn assert_v22(conn: &Connection) {
    let ver: i32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ver, 22, "3.x DB must start at v22 from app/database.py");
    let has_account_id: i64 = conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('earnings') WHERE name = 'account_id'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        has_account_id, 1,
        "3.x v22 schema must include earnings.account_id"
    );
    let has_idx: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_earnings_platform_source_date'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        has_idx, 1,
        "3.x v22 schema must name the unique index idx_earnings_platform_source_date"
    );
    let has_trigger: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master
                 WHERE type = 'trigger' AND name = 'register_earning_account'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        has_trigger, 1,
        "3.x v22 schema must include earning_accounts.migrate triggers"
    );
}

#[test]
#[should_panic(expected = "3.x v22 schema must include earning_accounts.migrate triggers")]
fn rejects_incomplete_v22_before_the_upgrade_can_repair_it() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(EMPTY_V22).unwrap();
    conn.execute_batch("DROP TRIGGER register_earning_account")
        .unwrap();
    assert_v22(&conn);
}

/// Upgrade the empty 3.x store before exercising retention, alerts and writes.
#[tokio::test]
async fn three_x_schema_sqlite_database_retention_and_alerts_dedupe() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("cashpilot.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(EMPTY_V22).unwrap();
        assert_v22(&conn);

        let now_ts = Utc::now().timestamp();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id, created_at) VALUES
             ('legacy_old', 5.0, 'USD', '2020-06-01', 'server', '11111111-1111-4111-8111-111111111111', '2020-06-01 00:00:00'),
             ('legacy_live', 15.0, 'USD', date('now'), 'server', '22222222-2222-4222-8222-222222222222', datetime('now'))",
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
    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
    );

    // 1. Run retention on the upgraded 3.x v22 database.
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

    // 2. Run alerts cooldown dedupe + recovery clear on the upgraded 3.x v22 database.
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

    // 3. Run save_earning (account-scoped + daily_low drop -> NULL) on the upgraded 3.x v22 DB.
    store
        .set_config("honeygain_email", "u@example.com")
        .unwrap();
    let stream = store
        .collector_account("honeygain", "honeygain_email", "u@example.com")
        .unwrap()
        .expect("collector_account on upgraded v22 DB");
    assert!(
        store
            .save_earning(&NewEarning {
                platform: "honeygain",
                balance: 10.0,
                currency: "USD",
                date: "2026-06-10",
                fx_rate_usd: Some(1.0),
                source: "server",
                earned: None,
                payout_address: Some("a1"),
                account_id: Some(&stream),
                collector: true,
                account: None,
            })
            .unwrap()
    );
    assert!(
        store
            .save_earning(&NewEarning {
                platform: "honeygain",
                balance: 7.0,
                currency: "USD",
                date: "2026-06-10",
                fx_rate_usd: Some(1.0),
                source: "server",
                earned: None,
                payout_address: Some("a2"),
                account_id: Some(&stream),
                collector: true,
                account: None,
            })
            .unwrap()
    );
    store.with_connection(|conn| {
        let (acc_id, daily_low, addr): (String, Option<f64>, Option<String>) = conn
            .query_row(
                "SELECT account_id, daily_low, payout_address FROM earnings
                 WHERE platform = 'honeygain' AND date = '2026-06-10'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(acc_id, stream);
        assert_eq!(daily_low, None);
        assert_eq!(addr.as_deref(), Some(""));
    });

    // 4. Run record_node_figures (baseline=lifetime, earned=SUM(lifetime-baseline), node_sources) on upgraded v22 DB.
    let t1 = store
        .record_node_figures(
            "mysterium",
            &[json!({
                "node": "0xv22node",
                "balance": 1.5,
                "lifetime": 5.0,
                "worker_id": 3,
                "account_id": "v22-acc",
            })],
            "MYST",
        )
        .unwrap();
    assert_eq!(t1.earned, 0.0);
    let t2 = store
        .record_node_figures(
            "mysterium",
            &[json!({
                "node": "0xv22node",
                "balance": 2.0,
                "lifetime": 6.25,
                "worker_id": 3,
                "account_id": "v22-acc",
            })],
            "MYST",
        )
        .unwrap();
    assert_eq!(t2.balance, 2.0);
    assert_eq!(t2.earned, 1.25);
    store.with_connection(|conn| {
        let ns_count: i64 = conn
            .query_row(
                "SELECT count(*) FROM node_sources WHERE platform = 'mysterium' AND node = '0xv22node'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ns_count, 1);
    });
}

fn catalog_with_active(
    base: &cashpilot_catalog::Catalog,
    slug: &str,
) -> std::sync::Arc<cashpilot_catalog::Catalog> {
    let entries: Vec<(std::path::PathBuf, Vec<u8>)> = base
        .services()
        .iter()
        .map(|svc| {
            let bytes = if svc.slug() == slug {
                String::from_utf8_lossy(svc.source())
                    .replacen("status: dead", "status: active", 1)
                    .into_bytes()
            } else {
                svc.source().to_vec()
            };
            (svc.path().to_path_buf(), bytes)
        })
        .collect();
    let refs: Vec<(std::path::PathBuf, &[u8])> = entries
        .iter()
        .map(|(p, b)| (p.clone(), b.as_slice()))
        .collect();
    std::sync::Arc::new(
        cashpilot_catalog::Catalog::load_entries(refs, cashpilot_bundled_assets::ratings_yml())
            .expect("override catalog must load"),
    )
}

#[tokio::test]
async fn collect_repocket_payout_account_guard_rejects_mid_collection_change_and_missing() {
    // Case 1: payout account changed mid-collection -> guard skips post-processing (no alert, no write).
    {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
        let settings = ServerSettings::read(&env).into_result().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

        store
            .set_config("repocket_email", "alice@example.com")
            .unwrap();
        store.set_config("repocket_password", "pw1").unwrap();
        store
            .save_deployment("repocket", "cid-rp", "running")
            .unwrap();

        let store_in_handler = store.clone();
        let router = Router::new()
            .route(
                "/v1/accounts:signInWithPassword",
                post(|| async { Json(json!({"idToken": "rp-id-1", "refreshToken": "rp-ref-1"})) }),
            )
            .route(
                "/api/reports/current",
                get(move || {
                    let s = store_in_handler.clone();
                    async move {
                        s.set_config("repocket_email", "bob@example.com").unwrap();
                        (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error": "boom"})),
                        )
                    }
                }),
            );
        let base = spawn_mock(router).await;
        let overrides = EndpointOverrides::new().with_base("repocket", &base);
        let mut srv = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);
        srv.catalog = catalog_with_active(&srv.catalog, "repocket");
        assert_eq!(
            srv.payout_account_key("repocket").as_deref(),
            Some("repocket_email")
        );

        let out = jobs::dispatch(&srv, Job::Collect).await;
        assert_eq!(
            out,
            Outcome::Collection {
                configured: 1,
                platforms_ok: 0
            }
        );
        assert!(
            store
                .list_alerts_by_kind("collector", 5)
                .unwrap()
                .is_empty(),
            "payout-account guard must skip alert recording when payout account changed mid-collection"
        );
    }

    // Case 2: payout account is missing (deleted mid-collection) -> guard skips post-processing.
    {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
        let settings = ServerSettings::read(&env).into_result().unwrap();
        let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

        store
            .set_config("repocket_email", "alice@example.com")
            .unwrap();
        store.set_config("repocket_password", "pw1").unwrap();
        store
            .save_deployment("repocket", "cid-rp", "running")
            .unwrap();

        let store_in_handler = store.clone();
        let router = Router::new()
            .route(
                "/v1/accounts:signInWithPassword",
                post(|| async { Json(json!({"idToken": "rp-id-2", "refreshToken": "rp-ref-2"})) }),
            )
            .route(
                "/api/reports/current",
                get(move || {
                    let s = store_in_handler.clone();
                    async move {
                        s.with_connection(|conn| {
                            conn.execute("DELETE FROM config WHERE key = 'repocket_email'", [])
                                .unwrap();
                        });
                        (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error": "boom"})),
                        )
                    }
                }),
            );
        let base = spawn_mock(router).await;
        let overrides = EndpointOverrides::new().with_base("repocket", &base);
        let mut srv = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);
        srv.catalog = catalog_with_active(&srv.catalog, "repocket");

        let out = jobs::dispatch(&srv, Job::Collect).await;
        assert_eq!(
            out,
            Outcome::Collection {
                configured: 1,
                platforms_ok: 0
            }
        );
        assert!(
            store
                .list_alerts_by_kind("collector", 5)
                .unwrap()
                .is_empty(),
            "payout-account guard must skip alert recording when payout account is missing"
        );
    }
}

#[tokio::test]
async fn collect_bytelixir_uses_previous_balance_for_withdrawable_fallback() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    store
        .set_config("bytelixir_session_cookie", "sess-123")
        .unwrap();
    store
        .save_deployment("bytelixir", "cid-bl", "running")
        .unwrap();

    // Seed a prior reading of $10.00 on bytelixir's collector_account stream.
    let stream = store
        .collector_account("bytelixir", "bytelixir_session_cookie", "sess-123")
        .unwrap()
        .expect("bytelixir stream");
    let today = Utc::now().format("%Y-%m-%d").to_string();
    assert!(
        store
            .save_earning(&cashpilot_store_server::NewEarning {
                platform: "bytelixir",
                balance: 10.0,
                currency: "USD",
                date: &today,
                fx_rate_usd: Some(1.0),
                source: "server",
                earned: None,
                payout_address: None,
                account_id: Some(&stream),
                collector: true,
                account: None,
            })
            .unwrap()
    );

    let withdrawable_cents = Arc::new(AtomicU64::new(500)); // $5.00 (< $10.00)
    let cents_in_handler = withdrawable_cents.clone();
    let router = Router::new()
        .route(
            "/",
            get(|| async { "<html><body>no split span balance here</body></html>" }),
        )
        .route(
            "/api/v1/user",
            get(move || {
                let cents = cents_in_handler.load(Ordering::SeqCst);
                async move { Json(json!({"data": {"balance": (cents as f64) / 100.0}})) }
            }),
        );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("bytelixir", &base);
    let srv = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);

    // 1. Withdrawable balance ($5.00) < previous_balance ($10.00) -> Unread.
    let out_low = jobs::dispatch(&srv, Job::Collect).await;
    assert_eq!(
        out_low,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 0
        },
        "withdrawable balance below previous_balance must return Unread"
    );
    assert_eq!(
        store
            .get_latest_balance("bytelixir", Some("USD"), None, Some(&stream))
            .unwrap(),
        Some(10.0)
    );
    assert_eq!(store.list_alerts_by_kind("collector", 5).unwrap().len(), 1);

    // 2. Withdrawable balance ($12.00) >= previous_balance ($10.00) -> accepted Reading.
    // Proves Context.previous_balance is wired: if previous_balance were None, this would return Unread.
    withdrawable_cents.store(1200, Ordering::SeqCst);
    let out_ok = jobs::dispatch(&srv, Job::Collect).await;
    assert_eq!(
        out_ok,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 1
        },
        "withdrawable balance >= previous_balance must succeed when previous_balance is wired"
    );
    assert_eq!(
        store
            .get_latest_balance("bytelixir", Some("USD"), None, Some(&stream))
            .unwrap(),
        Some(12.0)
    );
    assert!(
        store
            .list_alerts_by_kind("collector", 5)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn collect_aborts_run_on_collector_account_error_like_3x() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    store
        .set_config("honeygain_email", "alice@example.com")
        .unwrap();
    store.set_config("honeygain_password", "pw1").unwrap();
    store
        .save_deployment("honeygain", "cid-hg", "running")
        .unwrap();

    // Break collector_accounts so collector_account() returns Err.
    store.with_connection(|conn| {
        conn.execute("DROP TABLE collector_accounts", []).unwrap();
    });

    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
    );
    let out = jobs::dispatch(&srv, Job::Collect).await;
    assert_eq!(
        out,
        Outcome::Failed,
        "3.x aborts the whole run when collector_account() raises (app/main.py:3003)"
    );
    assert!(
        store
            .list_alerts_by_kind("collector", 5)
            .unwrap()
            .is_empty(),
        "3.x records no per-platform collector alert for a pre-check store error"
    );
}

#[tokio::test]
async fn collect_aborts_run_on_post_collection_payout_account_error_like_3x() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();

    store
        .set_config("repocket_email", "alice@example.com")
        .unwrap();
    store.set_config("repocket_password", "pw1").unwrap();
    store
        .save_deployment("repocket", "cid-rp", "running")
        .unwrap();

    let store_in_handler = store.clone();
    let router = Router::new()
        .route(
            "/v1/accounts:signInWithPassword",
            post(|| async { Json(json!({"idToken": "rp-id-3", "refreshToken": "rp-ref-3"})) }),
        )
        .route(
            "/api/reports/current",
            get(move || {
                let s = store_in_handler.clone();
                async move {
                    // The payout-account re-read after collection now fails.
                    s.with_connection(|conn| {
                        conn.execute("ALTER TABLE config RENAME TO config_gone", [])
                            .unwrap();
                    });
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": "boom"})),
                    )
                }
            }),
        );
    let base = spawn_mock(router).await;
    let overrides = EndpointOverrides::new().with_base("repocket", &base);
    let mut srv = ServerJobs::new(store.clone(), settings, HttpClient::default(), overrides);
    srv.catalog = catalog_with_active(&srv.catalog, "repocket");

    let out = jobs::dispatch(&srv, Job::Collect).await;
    assert_eq!(
        out,
        Outcome::Failed,
        "3.x fails the whole run when the post-collection payout_account() raises (app/main.py:2718)"
    );
}

#[tokio::test]
async fn privacy_purge_honours_saved_stamp_at_startup() {
    use cashpilot_scheduler::{Action, Clock, Origin, Restored, Scheduler};

    let cfg = SchedulerConfig {
        collection_interval_minutes: NonZeroU32::new(60).unwrap(),
        collection_timeout: None,
        updates_enabled: false,
        enabled_jobs: Some(IMPLEMENTED_JOBS),
    };
    let now = Clock {
        wall: Duration::from_secs(1_766_010_000),
        monotonic: Duration::from_secs(10),
    };

    // 1. Recent stamp (30 min ago): does NOT run at start; next tick is at start + 30 min.
    let recent = Restored {
        last_privacy_purge_at: Some(now.wall - Duration::from_secs(1800)),
        ..Restored::default()
    };
    let (sched_recent, actions_recent) = Scheduler::start(cfg, now, now, recent);
    let ran_recent = actions_recent
        .iter()
        .any(|a| matches!(a, Action::Run(r) if r.job == Job::PrivacyPurge));
    assert!(
        !ran_recent,
        "PrivacyPurge must not run at start when last purge is < 1 h old"
    );
    assert_eq!(
        sched_recent.next_at(Job::PrivacyPurge),
        Some(now.wall + Duration::from_secs(1800))
    );

    // 2. Stale stamp (61 min ago): runs immediately at start; next tick is at start + 1 h.
    let stale = Restored {
        last_privacy_purge_at: Some(now.wall - Duration::from_secs(3660)),
        ..Restored::default()
    };
    let (mut sched_stale, actions_stale) = Scheduler::start(cfg, now, now, stale);
    let startup_run = actions_stale.iter().find_map(|a| match a {
        Action::Run(r) if r.job == Job::PrivacyPurge && r.origin == Origin::Startup => Some(*r),
        _ => None,
    });
    let run = startup_run.expect("PrivacyPurge must run at start when last purge is > 1 h old");
    assert_eq!(
        sched_stale.next_at(Job::PrivacyPurge),
        Some(now.wall + Duration::from_secs(3600))
    );
    let finish_actions = sched_stale.finish(run, now, Outcome::Success);
    assert_eq!(
        finish_actions,
        vec![Action::SavePrivacyPurgeStamp(now.wall)]
    );
    sched_stale.privacy_purge_saved(now.wall, true);
    assert_eq!(sched_stale.last_privacy_purge_at(), Some(now.wall));

    // 3. ServerStoreStamps round-trips Stamp::PrivacyPurge durably.
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let stamps = ServerStoreStamps::new(store);
    stamps.save(Stamp::PrivacyPurge(now.wall)).await.unwrap();
    let restored = stamps.restore().await;
    assert_eq!(restored.last_privacy_purge_at, Some(now.wall));
}

/// Like 3.x `_purge_once` (`asyncio.timeout(PURGE_BUDGET_S)`), data retention must
/// stop its SQLite work when the budget expires, not only check the clock between steps. A slow
/// delete (here a trigger that scans a large cross join) is interrupted and rolled back.
#[tokio::test]
async fn data_retention_interrupts_a_slow_statement_when_its_budget_expires() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let empty_mock = spawn_mock(Router::new()).await;
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &empty_mock)
            .with_base("exchange_rates_fiat", &empty_mock),
    );
    store.with_connection(|conn| {
        conn.execute_batch(
            "CREATE TABLE pad (n INTEGER);
             WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 4000)
             INSERT INTO pad SELECT x FROM c;
             INSERT INTO health_events (slug, event, created_at)
             VALUES ('a', 'x', '2000-01-01 00:00:00'), ('b', 'x', '2000-01-01 00:00:00'),
                    ('c', 'x', '2000-01-01 00:00:00'), ('d', 'x', '2000-01-01 00:00:00');
             CREATE TRIGGER slow_purge BEFORE DELETE ON health_events
             BEGIN
                 SELECT count(*) FROM pad a, pad b WHERE a.n + b.n < 0;
             END;",
        )
        .unwrap();
    });

    let started = std::time::Instant::now();
    let out = jobs::maintenance::run_data_retention_with_cutoff_and_budget(
        &srv,
        0,
        Duration::from_millis(200),
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(out, Outcome::Failed);
    assert!(
        elapsed < Duration::from_millis(1_500),
        "retention ran {elapsed:?} past its 200 ms budget instead of being interrupted"
    );
    let kept: i64 = store.with_connection(|conn| {
        conn.query_row("SELECT COUNT(*) FROM health_events", [], |r| r.get(0))
            .unwrap()
    });
    assert_eq!(
        kept, 4,
        "an interrupted purge must roll back and delete nothing"
    );
}

#[tokio::test]
async fn exchange_rates_fetches_coingecko_and_frankfurter_and_preserves_cache_semantics() {
    use axum::http::Uri;
    use cashpilot_server_jobs::jobs::exchange_rates::{
        CRYPTO_IDS, LiveRates, OVERRIDE_CRYPTO_KEY, OVERRIDE_FIAT_KEY, STALE_THRESHOLD_SECS,
    };
    use std::sync::{Arc, Mutex};

    let seen_crypto_query: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_fiat_query: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let crypto_q = Arc::clone(&seen_crypto_query);
    let crypto_router = Router::new().route(
        "/api/v3/simple/price",
        get(move |uri: Uri| {
            let crypto_q = Arc::clone(&crypto_q);
            async move {
                *crypto_q.lock().unwrap() = uri.query().map(str::to_owned);
                let mut map = serde_json::Map::new();
                for (idx, &(_, cg_id)) in CRYPTO_IDS.iter().enumerate() {
                    map.insert(cg_id.to_owned(), json!({ "usd": (idx + 1) as f64 * 0.5 }));
                }
                Json(serde_json::Value::Object(map))
            }
        }),
    );

    let fiat_q = Arc::clone(&seen_fiat_query);
    let fiat_router = Router::new().route(
        "/v2/rates",
        get(move |uri: Uri| {
            let fiat_q = Arc::clone(&fiat_q);
            async move {
                *fiat_q.lock().unwrap() = uri.query().map(str::to_owned);
                Json(json!([
                    {"date": "2025-12-17", "base": "USD", "quote": "EUR", "rate": 0.92},
                    {"date": "2025-12-17", "base": "USD", "quote": "GBP", "rate": 0.79}
                ]))
            }
        }),
    );

    let cg_base = spawn_mock(crypto_router).await;
    let ff_base = spawn_mock(fiat_router).await;
    let overrides = EndpointOverrides::new()
        .with_base(OVERRIDE_CRYPTO_KEY, &cg_base)
        .with_base(OVERRIDE_FIAT_KEY, &ff_base);
    let rates = LiveRates::new();
    let t1 = 1_766_000_000.0;

    // Never fetched -> both sources and aggregate are stale.
    let before = rates.cache_snapshot();
    assert!(before.crypto_rates_stale(t1));
    assert!(before.fiat_rates_stale(t1));
    assert!(before.rates_stale(t1));
    assert_eq!(before.to_usd(10.0, "USD"), Some(10.0));
    assert_eq!(before.to_usd(10.0, "MYST"), None);

    rates
        .refresh_at(&HttpClient::default(), &overrides, t1)
        .await;

    let expected_ids = CRYPTO_IDS
        .iter()
        .map(|&(_, id)| id)
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        seen_crypto_query.lock().unwrap().as_deref(),
        Some(format!("ids={expected_ids}&vs_currencies=usd").as_str())
    );
    assert_eq!(
        seen_fiat_query.lock().unwrap().as_deref(),
        Some("base=USD&date=2025-12-17")
    );

    let after = rates.cache_snapshot();
    assert!(!after.crypto_rates_stale(t1 + 60.0));
    assert!(!after.fiat_rates_stale(t1 + 60.0));
    assert!(!after.rates_stale(t1 + 60.0));
    assert!(after.rates_stale(t1 + STALE_THRESHOLD_SECS + 1.0));
    assert_eq!(after.crypto_usd.len(), CRYPTO_IDS.len());
    assert!(CRYPTO_IDS.contains(&("NANO", "nano")));
    assert_eq!(after.crypto_usd.get("MYST"), Some(&0.5));
    assert_eq!(
        after.crypto_usd.get("TRX"),
        Some(&(CRYPTO_IDS.len() as f64 * 0.5))
    );
    assert_eq!(after.fiat.get("USD"), Some(&1.0));
    assert_eq!(after.fiat.get("EUR"), Some(&0.92));
    assert_eq!(after.fiat.get("GBP"), Some(&0.79));
    assert!((after.to_usd(92.0, "EUR").unwrap() - 100.0).abs() < 1e-9);
    assert!((after.to_usd(20.0, "MYST").unwrap() - 10.0).abs() < 1e-9);

    // Partial CoinGecko update keeps omitted coins; partial Frankfurter v2 update
    // merges into the existing fiat map and only drops an older currency once its
    // quote date is more than MAX_CARRY_FORWARD_DAYS (10) before the requested day.
    let partial_cg = spawn_mock(Router::new().route(
        "/api/v3/simple/price",
        get(|| async { Json(json!({ "bitcoin": { "usd": 95000.0 } })) }),
    ))
    .await;
    let updated_ff = spawn_mock(Router::new().route(
        "/v2/rates",
        get(|| async {
            Json(json!([
                {"date": "2025-12-17", "base": "USD", "quote": "EUR", "rate": 0.80}
            ]))
        }),
    ))
    .await;
    let overrides2 = EndpointOverrides::new()
        .with_base(OVERRIDE_CRYPTO_KEY, &partial_cg)
        .with_base(OVERRIDE_FIAT_KEY, &updated_ff);
    rates
        .refresh_at(&HttpClient::default(), &overrides2, t1 + 900.0)
        .await;

    let after2 = rates.cache_snapshot();
    assert_eq!(after2.crypto_usd.get("BTC"), Some(&95000.0));
    assert_eq!(
        after2.crypto_usd.get("MYST"),
        Some(&0.5),
        "omitted CoinGecko tokens must keep their cached price (app/exchange_rates.py:142-145)"
    );
    assert_eq!(after2.fiat.get("USD"), Some(&1.0));
    assert_eq!(after2.fiat.get("EUR"), Some(&0.80));
    assert_eq!(
        after2.fiat.get("GBP"),
        Some(&0.79),
        "a partial Frankfurter v2 answer must keep still-fresh GBP instead of wiping it"
    );

    // An incoming quote with an older date must not replace a cached quote with
    // a newer date, while a new currency from the same answer still merges in.
    let older_eur_ff = spawn_mock(Router::new().route(
        "/v2/rates",
        get(|| async {
            Json(json!([
                {"date": "2025-12-15", "base": "USD", "quote": "EUR", "rate": 0.55},
                {"date": "2025-12-17", "base": "USD", "quote": "JPY", "rate": 154.0}
            ]))
        }),
    ))
    .await;
    let overrides_older = EndpointOverrides::new()
        .with_base(OVERRIDE_CRYPTO_KEY, &partial_cg)
        .with_base(OVERRIDE_FIAT_KEY, &older_eur_ff);
    rates
        .refresh_at(&HttpClient::default(), &overrides_older, t1 + 1800.0)
        .await;
    let after_older = rates.cache_snapshot();
    assert_eq!(
        after_older.fiat.get("EUR"),
        Some(&0.80),
        "an older quote date must not replace a newer cached quote"
    );
    assert_eq!(
        after_older.fiat_dates.get("EUR").map(String::as_str),
        Some("2025-12-17")
    );
    assert_eq!(after_older.fiat.get("JPY"), Some(&154.0));

    // Eleven days later (2025-12-28): a partial answer with only EUR drops GBP
    // because its 2025-12-17 quote date is now 11 days old (> MAX_CARRY_FORWARD_DAYS).
    let later_ff = spawn_mock(Router::new().route(
        "/v2/rates",
        get(|| async {
            Json(json!([
                {"date": "2025-12-28", "base": "USD", "quote": "EUR", "rate": 0.85}
            ]))
        }),
    ))
    .await;
    let overrides3 = EndpointOverrides::new()
        .with_base(OVERRIDE_CRYPTO_KEY, &partial_cg)
        .with_base(OVERRIDE_FIAT_KEY, &later_ff);
    rates
        .refresh_at(&HttpClient::default(), &overrides3, t1 + 11.0 * 86_400.0)
        .await;
    let after3 = rates.cache_snapshot();
    assert_eq!(after3.fiat.get("EUR"), Some(&0.85));
    assert!(
        !after3.fiat.contains_key("GBP"),
        "GBP quote older than MAX_CARRY_FORWARD_DAYS must be dropped on later refresh"
    );
}

#[tokio::test]
async fn exchange_rates_tracks_per_source_staleness_and_survives_errors_and_timeouts() {
    use axum::http::StatusCode;
    use cashpilot_server_jobs::jobs::exchange_rates::{
        LiveRates, OVERRIDE_CRYPTO_KEY, OVERRIDE_FIAT_KEY,
    };

    let t = 1_766_010_000.0;

    // 1. CoinGecko 500 leaves crypto stale while Frankfurter 200 marks fiat fresh.
    let cg_500 = spawn_mock(Router::new().route(
        "/api/v3/simple/price",
        get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "oops") }),
    ))
    .await;
    let ff_200 = spawn_mock(Router::new().route(
        "/v2/rates",
        get(|| async {
            Json(json!([
                {"date": "2025-12-17", "base": "USD", "quote": "EUR", "rate": 0.92}
            ]))
        }),
    ))
    .await;
    let rates = LiveRates::new();
    rates
        .refresh_at(
            &HttpClient::default(),
            &EndpointOverrides::new()
                .with_base(OVERRIDE_CRYPTO_KEY, &cg_500)
                .with_base(OVERRIDE_FIAT_KEY, &ff_200),
            t,
        )
        .await;
    let snap = rates.cache_snapshot();
    assert!(snap.crypto_rates_stale(t));
    assert!(!snap.fiat_rates_stale(t));
    assert!(
        snap.rates_stale(t),
        "aggregate stale must reflect the worse source"
    );
    assert_eq!(snap.fiat.get("EUR"), Some(&0.92));

    // 2. Frankfurter 503 leaves fiat stale while CoinGecko 200 marks crypto fresh.
    let cg_200 = spawn_mock(Router::new().route(
        "/api/v3/simple/price",
        get(|| async { Json(json!({ "mysterium": { "usd": 0.12 } })) }),
    ))
    .await;
    let ff_503 = spawn_mock(Router::new().route(
        "/v2/rates",
        get(|| async { (StatusCode::SERVICE_UNAVAILABLE, "down") }),
    ))
    .await;
    let rates2 = LiveRates::new();
    rates2
        .refresh_at(
            &HttpClient::default(),
            &EndpointOverrides::new()
                .with_base(OVERRIDE_CRYPTO_KEY, &cg_200)
                .with_base(OVERRIDE_FIAT_KEY, &ff_503),
            t,
        )
        .await;
    let snap2 = rates2.cache_snapshot();
    assert!(!snap2.crypto_rates_stale(t));
    assert!(snap2.fiat_rates_stale(t));
    assert!(snap2.rates_stale(t));
    assert_eq!(snap2.crypto_usd.get("MYST"), Some(&0.12));

    // Seed a full fiat map (and a fiat clock) so step 3 would catch a wipe.
    let ff_full = spawn_mock(Router::new().route(
        "/v2/rates",
        get(|| async {
            Json(json!([
                {"date": "2025-12-17", "base": "USD", "quote": "EUR", "rate": 0.92},
                {"date": "2025-12-17", "base": "USD", "quote": "GBP", "rate": 0.79},
                {"date": "2025-12-17", "base": "USD", "quote": "JPY", "rate": 150.0}
            ]))
        }),
    ))
    .await;
    rates2
        .refresh_at(
            &HttpClient::default(),
            &EndpointOverrides::new()
                .with_base(OVERRIDE_CRYPTO_KEY, &cg_500)
                .with_base(OVERRIDE_FIAT_KEY, &ff_full),
            t + 100.0,
        )
        .await;
    let seeded = rates2.cache_snapshot();
    assert_eq!(seeded.fiat.len(), 4);
    assert_eq!(seeded.fiat_last_fetch, t + 100.0);
    assert_eq!(seeded.crypto_last_fetch, t);

    // 3. Timeout and bad JSON leave previously cached values and clocks untouched.
    let slow_cg = spawn_mock(Router::new().route(
        "/api/v3/simple/price",
        get(|| async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Json(json!({ "mysterium": { "usd": 99.0 } }))
        }),
    ))
    .await;
    let bad_ff = spawn_mock(
        Router::new().route("/v2/rates", get(|| async { (StatusCode::OK, "not-json") })),
    )
    .await;
    let short_client = HttpClient::new(Duration::from_millis(80));
    rates2
        .refresh_at(
            &short_client,
            &EndpointOverrides::new()
                .with_base(OVERRIDE_CRYPTO_KEY, &slow_cg)
                .with_base(OVERRIDE_FIAT_KEY, &bad_ff),
            t + 5000.0,
        )
        .await;
    let snap3 = rates2.cache_snapshot();
    assert_eq!(snap3.crypto_usd.get("MYST"), Some(&0.12));
    assert_eq!(snap3.crypto_last_fetch, t);
    assert_eq!(
        snap3.fiat, seeded.fiat,
        "bad JSON must not wipe the fiat map"
    );
    assert_eq!(snap3.fiat_last_fetch, t + 100.0);
}

#[tokio::test]
async fn exchange_rates_job_runs_at_startup_and_every_15_min_and_chains_collect() {
    use cashpilot_scheduler::{Action, Clock, Origin, Restored, Scheduler};

    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mock = spawn_mock(
        Router::new()
            .route(
                "/api/v3/simple/price",
                get(|| async { Json(json!({ "mysterium": { "usd": 0.25 } })) }),
            )
            .route(
                "/v2/rates",
                get(move || {
                    let day = today.clone();
                    async move {
                        Json(json!([
                            {"date": day, "base": "USD", "quote": "EUR", "rate": 0.80}
                        ]))
                    }
                }),
            ),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let srv = ServerJobs::new(
        store.clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &mock)
            .with_base("exchange_rates_fiat", &mock),
    );

    // Direct dispatch populates LiveRates and RuntimeHealth.exchange_rates_usd.
    assert_eq!(
        jobs::dispatch(&srv, Job::ExchangeRates).await,
        Outcome::Success
    );
    assert_eq!(srv.rates.snapshot().crypto_usd.get("MYST"), Some(&0.25));
    assert_eq!(srv.rates.snapshot().fiat.get("EUR"), Some(&0.80));
    let health = srv.health_snapshot();
    assert_eq!(health.exchange_rates_usd.get("MYST"), Some(&0.25));
    assert!((health.exchange_rates_usd["EUR"] - 1.25).abs() < 1e-9);

    // Scheduler contract: runs at startup, schedules every 15 min (900 s), and
    // chains startup Collect after startup ExchangeRates finishes.
    let cfg = SchedulerConfig {
        collection_interval_minutes: NonZeroU32::new(60).unwrap(),
        collection_timeout: None,
        updates_enabled: false,
        enabled_jobs: Some(IMPLEMENTED_JOBS),
    };
    let start = Clock {
        wall: Duration::from_secs(1_766_000_000),
        monotonic: Duration::from_secs(0),
    };
    let (mut sched, actions) = Scheduler::start(cfg, start, start, Restored::default());
    let startup_run = actions
        .iter()
        .find_map(|a| match a {
            Action::Run(r) if r.job == Job::ExchangeRates && r.origin == Origin::Startup => {
                Some(*r)
            }
            _ => None,
        })
        .expect("ExchangeRates must run at startup (app/main.py:4151)");
    assert_eq!(
        sched.next_at(Job::ExchangeRates),
        Some(start.wall + Duration::from_secs(900)),
        "ExchangeRates must repeat every 15 minutes (app/main.py:4074)"
    );
    let after_finish = sched.finish(startup_run, start, Outcome::Success);
    assert!(
        after_finish
            .iter()
            .any(|a| matches!(a, Action::BeginCollection(r) if r.origin == Origin::Startup)),
        "startup Collect must run right after startup ExchangeRates finishes (app/main.py:4150-4152)"
    );
}

/// One CoinGecko + Frankfurter refresh at `now` against bodies served by a local mock.
async fn refresh_quotes(
    rates: &cashpilot_server_jobs::LiveRates,
    crypto: serde_json::Value,
    fiat: serde_json::Value,
    now: f64,
) {
    use cashpilot_server_jobs::jobs::exchange_rates::{OVERRIDE_CRYPTO_KEY, OVERRIDE_FIAT_KEY};
    let mock = spawn_mock(
        Router::new()
            .route(
                "/api/v3/simple/price",
                get(move || async move { Json(crypto) }),
            )
            .route("/v2/rates", get(move || async move { Json(fiat) })),
    )
    .await;
    rates
        .refresh_at(
            &HttpClient::default(),
            &EndpointOverrides::new()
                .with_base(OVERRIDE_CRYPTO_KEY, &mock)
                .with_base(OVERRIDE_FIAT_KEY, &mock),
            now,
        )
        .await;
}

/// Every CoinGecko id quoted at `usd`.
fn every_coin(usd: f64) -> serde_json::Value {
    cashpilot_server_jobs::CRYPTO_IDS
        .iter()
        .map(|&(_, id)| (id.to_owned(), json!({ "usd": usd })))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

const QUOTE_T0: f64 = 1_766_020_000.0;
const QUOTE_T1: f64 = QUOTE_T0 + 900.0;

fn valid_fiat_2025_12_18() -> serde_json::Value {
    json!([{ "date": "2025-12-18", "base": "USD", "quote": "EUR", "rate": 0.92 }])
}

/// Seeds every coin at 1.0 (crypto clock at `QUOTE_T0`).
async fn seeded_rates() -> cashpilot_server_jobs::LiveRates {
    let rates = cashpilot_server_jobs::LiveRates::new();
    refresh_quotes(&rates, every_coin(1.0), valid_fiat_2025_12_18(), QUOTE_T0).await;
    let seeded = rates.cache_snapshot();
    assert_eq!(
        seeded.crypto_usd.len(),
        cashpilot_server_jobs::CRYPTO_IDS.len()
    );
    assert!(seeded.crypto_usd.values().all(|p| *p == 1.0));
    assert_eq!(seeded.crypto_last_fetch, QUOTE_T0);
    rates
}

/// `price = (data.get(cg_id) or {}).get("usd")`; `if price is not None` skips a null
/// price for that coin only, and the clock still advances (app/exchange_rates.py:141-146).
#[tokio::test]
async fn exchange_rates_null_usd_price_skips_only_that_coin() {
    let rates = seeded_rates().await;
    refresh_quotes(
        &rates,
        json!({ "mysterium": { "usd": null }, "uprock": {}, "bitcoin": { "usd": 2.0 } }),
        valid_fiat_2025_12_18(),
        QUOTE_T1,
    )
    .await;
    let snap = rates.cache_snapshot();
    assert_eq!(snap.crypto_usd.get("MYST"), Some(&1.0));
    assert_eq!(snap.crypto_usd.get("UPT"), Some(&1.0));
    assert_eq!(snap.crypto_usd.get("BTC"), Some(&2.0));
    assert_eq!(snap.crypto_last_fetch, QUOTE_T1);
}

/// A price `float()` rejects raises inside the 3.x loop: the coins before it were
/// already written in place, the rest stay as cached, and the clock does not advance.
#[tokio::test]
async fn exchange_rates_non_numeric_price_keeps_earlier_writes_and_freezes_the_clock() {
    let rates = seeded_rates().await;
    // CRYPTO_IDS order: MYST (mysterium), ANYONE (airtor-protocol), UPT (uprock), ...
    refresh_quotes(
        &rates,
        json!({
            "mysterium": { "usd": "5" },
            "airtor-protocol": { "usd": "abc" },
            "uprock": { "usd": 7.0 },
        }),
        valid_fiat_2025_12_18(),
        QUOTE_T1,
    )
    .await;
    let snap = rates.cache_snapshot();
    assert_eq!(
        snap.crypto_usd.get("MYST"),
        Some(&5.0),
        "float(\"5\") was written first"
    );
    assert_eq!(snap.crypto_usd.get("ANYONE"), Some(&1.0));
    assert_eq!(
        snap.crypto_usd.get("UPT"),
        Some(&1.0),
        "the loop stopped before uprock"
    );
    assert_eq!(snap.crypto_last_fetch, QUOTE_T0);
    assert_eq!(snap.fiat_last_fetch, QUOTE_T1, "fiat is independent");

    // A list price raises TypeError the same way.
    refresh_quotes(
        &rates,
        json!({ "mysterium": { "usd": 6.0 }, "airtor-protocol": { "usd": [1] } }),
        valid_fiat_2025_12_18(),
        QUOTE_T1 + 900.0,
    )
    .await;
    let snap = rates.cache_snapshot();
    assert_eq!(snap.crypto_usd.get("MYST"), Some(&6.0));
    assert_eq!(snap.crypto_usd.get("ANYONE"), Some(&1.0));
    assert_eq!(snap.crypto_last_fetch, QUOTE_T0);
}

/// 3.x stores `float(price)` as is: zero, negatives, `true -> 1.0` and numeric strings
/// (whitespace and digit underscores allowed) all land in the cache and the clock advances.
#[tokio::test]
async fn exchange_rates_zero_negative_and_bool_prices_are_stored_like_float() {
    let rates = seeded_rates().await;
    refresh_quotes(
        &rates,
        json!({
            "mysterium": { "usd": 0 },
            "airtor-protocol": { "usd": -1.5 },
            "uprock": { "usd": true },
            "tether": { "usd": " 1_000.5 " },
            "usd-coin": { "usd": false },
        }),
        valid_fiat_2025_12_18(),
        QUOTE_T1,
    )
    .await;
    let snap = rates.cache_snapshot();
    assert_eq!(snap.crypto_usd.get("MYST"), Some(&0.0));
    assert_eq!(snap.crypto_usd.get("ANYONE"), Some(&-1.5));
    assert_eq!(snap.crypto_usd.get("UPT"), Some(&1.0));
    assert_eq!(snap.crypto_usd.get("USDT"), Some(&1000.5));
    assert_eq!(snap.crypto_usd.get("USDC"), Some(&0.0));
    assert_eq!(snap.crypto_last_fetch, QUOTE_T1);
    // 3.x `to_usd` multiplies by the held quote, 0 and negatives included.
    assert_eq!(snap.to_usd(20.0, "MYST"), Some(0.0));
    assert_eq!(snap.to_usd(2.0, "ANYONE"), Some(-3.0));
    assert_eq!(rates.to_usd(20.0, "MYST"), Some(0.0));
}

/// The collector mirror (`fx_rate_usd`, 3.x `to_usd(1.0, token)`) keeps a 0 or negative
/// crypto quote; only a non-finite quote, or a fiat rate that is not positive, stays out.
#[tokio::test]
async fn exchange_rates_job_mirrors_zero_and_negative_crypto_quotes_for_collectors() {
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mock = spawn_mock(
        Router::new()
            .route(
                "/api/v3/simple/price",
                get(|| async {
                    Json(json!({
                        "mysterium": { "usd": 0 },
                        "airtor-protocol": { "usd": -1.5 },
                        "uprock": { "usd": "nan" },
                    }))
                }),
            )
            .route(
                "/v2/rates",
                get(move || {
                    let day = today.clone();
                    async move {
                        Json(json!([
                            {"date": day, "base": "USD", "quote": "EUR", "rate": 0.80}
                        ]))
                    }
                }),
            ),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let srv = ServerJobs::new(
        store,
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &mock)
            .with_base("exchange_rates_fiat", &mock),
    );
    assert_eq!(
        jobs::dispatch(&srv, Job::ExchangeRates).await,
        Outcome::Success
    );
    let health = srv.health_snapshot();
    assert_eq!(health.exchange_rates_usd.get("MYST"), Some(&0.0));
    assert_eq!(health.exchange_rates_usd.get("ANYONE"), Some(&-1.5));
    assert_eq!(health.exchange_rates_usd.get("UPT"), None);
    assert_eq!(health.exchange_rates_usd.get("CHF"), None);
    assert!((health.exchange_rates_usd["EUR"] - 1.25).abs() < 1e-9);
}

/// `(data.get(cg_id) or {})`: a falsy entry (`0`, `[]`, `""`, `false`) is skipped; a
/// truthy non-object entry has no `.get` and raises, keeping earlier writes and the
/// old clock.
#[tokio::test]
async fn exchange_rates_non_object_entry_skips_falsy_and_stops_at_truthy() {
    let rates = seeded_rates().await;
    // CRYPTO_IDS order: mysterium, airtor-protocol, uprock, tether, usd-coin, ...
    refresh_quotes(
        &rates,
        json!({
            "mysterium": 0,
            "airtor-protocol": [],
            "uprock": { "usd": 3.0 },
            "tether": "x",
            "usd-coin": { "usd": 9.0 },
        }),
        valid_fiat_2025_12_18(),
        QUOTE_T1,
    )
    .await;
    let snap = rates.cache_snapshot();
    assert_eq!(snap.crypto_usd.get("MYST"), Some(&1.0));
    assert_eq!(snap.crypto_usd.get("ANYONE"), Some(&1.0));
    assert_eq!(
        snap.crypto_usd.get("UPT"),
        Some(&3.0),
        "written before the raise"
    );
    assert_eq!(snap.crypto_usd.get("USDT"), Some(&1.0));
    assert_eq!(snap.crypto_usd.get("USDC"), Some(&1.0), "never reached");
    assert_eq!(snap.crypto_last_fetch, QUOTE_T0);
}

/// One falsy entry must not cost the remaining coins their update or the clock.
#[tokio::test]
async fn exchange_rates_mixed_batch_updates_the_good_coins_and_advances_the_clock() {
    let rates = seeded_rates().await;
    let mut body = every_coin(2.0);
    body["pearl-2"] = json!(false);
    refresh_quotes(&rates, body, valid_fiat_2025_12_18(), QUOTE_T1).await;
    let snap = rates.cache_snapshot();
    let updated = snap.crypto_usd.values().filter(|p| **p == 2.0).count();
    assert_eq!(updated, cashpilot_server_jobs::CRYPTO_IDS.len() - 1);
    assert_eq!(snap.crypto_usd.get("PRL"), Some(&1.0));
    assert_eq!(snap.crypto_last_fetch, QUOTE_T1);
    assert!(!snap.crypto_rates_stale(QUOTE_T1 + 60.0));
}

/// Frankfurter v2 requires positive finite numeric rates in a JSON array; any
/// malformed payload (non-positive, non-numeric, wrong base, non-array, empty)
/// fails closed and keeps the last-known fiat map and clock untouched.
#[tokio::test]
async fn exchange_rates_fiat_map_is_stored_as_given_and_to_usd_guards_it() {
    let rates = cashpilot_server_jobs::LiveRates::new();
    refresh_quotes(
        &rates,
        json!({}),
        json!([
            {"date": "2025-12-18", "base": "USD", "quote": "GBP", "rate": 0.8},
            {"date": "2025-12-18", "base": "USD", "quote": "JPY", "rate": 150.0}
        ]),
        QUOTE_T0,
    )
    .await;
    let snap = rates.cache_snapshot();
    assert_eq!(snap.fiat.get("USD"), Some(&1.0));
    assert_eq!(snap.fiat.get("GBP"), Some(&0.8));
    assert_eq!(snap.fiat.get("JPY"), Some(&150.0));
    assert_eq!(
        snap.fiat_dates.get("GBP").map(String::as_str),
        Some("2025-12-18")
    );
    assert_eq!(snap.fiat_last_fetch, QUOTE_T0);
    assert!((snap.to_usd(8.0, "GBP").unwrap() - 10.0).abs() < 1e-9);

    for bad in [
        json!([{"date": "2025-12-18", "base": "USD", "quote": "EUR", "rate": "x"}]),
        json!([{"date": "2025-12-18", "base": "USD", "quote": "EUR", "rate": 0}]),
        json!([{"date": "2025-12-18", "base": "USD", "quote": "EUR", "rate": -1}]),
        json!([{"date": "2025-12-18", "base": "USD", "quote": "EUR", "rate": null}]),
        json!([{"date": "2025-12-18", "base": "EUR", "quote": "GBP", "rate": 0.8}]),
        json!([]),
        json!({ "rates": { "EUR": 0.9 } }),
        json!([1, 2]),
    ] {
        refresh_quotes(&rates, json!({}), bad, QUOTE_T1).await;
        let after = rates.cache_snapshot();
        assert_eq!(after.fiat, snap.fiat);
        assert_eq!(after.fiat_last_fetch, QUOTE_T0);
    }
}

/// Known difference: Python's `float()` reads fullwidth digits (`float("１２３") == 123.0`);
/// Rust rejects them. The rejection must fail closed exactly like a 3.x `ValueError`:
/// the batch stops, earlier coins stay written, later coins and the clock are untouched.
#[tokio::test]
async fn exchange_rates_fullwidth_digit_price_stops_the_batch_and_freezes_the_clock() {
    let rates = seeded_rates().await;
    // CRYPTO_IDS order: mysterium, airtor-protocol, uprock, ...
    refresh_quotes(
        &rates,
        json!({
            "mysterium": { "usd": 4.0 },
            "airtor-protocol": { "usd": "１２３" },
            "uprock": { "usd": 7.0 },
        }),
        valid_fiat_2025_12_18(),
        QUOTE_T1,
    )
    .await;
    let snap = rates.cache_snapshot();
    assert_eq!(snap.crypto_usd.get("MYST"), Some(&4.0));
    assert_eq!(snap.crypto_usd.get("ANYONE"), Some(&1.0));
    assert_eq!(snap.crypto_usd.get("UPT"), Some(&1.0));
    assert_eq!(snap.crypto_last_fetch, QUOTE_T0);
}

#[tokio::test]
async fn s7c_exchange_rates_job_refreshes_quotes_without_export_cache() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let daily_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = daily_calls.clone();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mock = spawn_mock(Router::new().fallback(move |uri: axum::http::Uri| {
        if uri.query().is_some_and(|q| q.contains("from=")) {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let day = today.clone();
        async move { Json(json!([{"date": day, "base": "USD", "quote": "EUR", "rate": 0.91}])) }
    }))
    .await;
    let jobs = ServerJobs::new(
        store,
        settings,
        HttpClient::default(),
        EndpointOverrides::new()
            .with_base("exchange_rates", &mock)
            .with_base("exchange_rates_fiat", &mock),
    );
    let outcome = jobs::exchange_rates::run_exchange_rates(&jobs).await;
    assert_eq!(daily_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(jobs.rates.snapshot().fiat.get("EUR"), Some(&0.91));
    assert_eq!(outcome, Outcome::Success);
}

#[tokio::test]
async fn s7d_daily_fiat_rejects_malformed_rates_and_maps_404() {
    let mock = spawn_mock(Router::new().fallback(|uri: axum::http::Uri| async move {
        let query = uri.query().unwrap_or_default();
        if query.contains("quotes=ARS") {
            return (axum::http::StatusCode::NOT_FOUND, Json(json!({}))).into_response();
        }
        let body = if query.contains("quotes=GBP") {
            json!([{"date": "2026-11-02", "base": "USD", "quote": "GBP", "rate": 0.93}])
        } else if query.contains("quotes=EUR") {
            json!([
                {"date": "2026-11-01", "base": "USD", "quote": "EUR", "rate": 0.93},
                {"date": "2026-11-02", "base": "USD", "quote": "EUR", "rate": true}
            ])
        } else {
            json!([
                {"date": "2026-11-01", "base": "USD", "quote": "JPY", "rate": 100},
                {"date": "2026-11-02", "base": "USD", "quote": "JPY", "rate": "101"}
            ])
        };
        Json(body).into_response()
    }))
    .await;
    let rates = cashpilot_server_jobs::LiveRates::with_provider(
        HttpClient::default(),
        EndpointOverrides::new().with_base("exchange_rates_fiat", mock),
    );
    let start = NaiveDate::from_ymd_opt(2026, 11, 1)
        .unwrap()
        .signed_duration_since(NaiveDate::from_ymd_opt(1970, 1, 1).unwrap())
        .num_days();
    let end = start + 30;
    for currency in ["EUR", "JPY"] {
        assert_eq!(
            rates.fetch_daily_fiat_on_demand(currency, start, end).await,
            Err(cashpilot_server_jobs::jobs::exchange_rates::DailyFiatError::Unavailable),
            "{currency}"
        );
    }
    // Uncovered opening date on the blended series (missing first day) maps to UnknownFiat (400).
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("GBP", start, end).await,
        Err(cashpilot_server_jobs::jobs::exchange_rates::DailyFiatError::UnknownFiat)
    );
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("ARS", start, end).await,
        Err(cashpilot_server_jobs::jobs::exchange_rates::DailyFiatError::UnknownFiat)
    );
}

#[tokio::test]
async fn frankfurter_v2_live_refresh_uses_explicit_date_filters_non_fiat_and_rejects_future_or_stale()
 {
    use axum::http::Uri;
    use cashpilot_server_jobs::jobs::exchange_rates::{
        LiveRates, OVERRIDE_CRYPTO_KEY, OVERRIDE_FIAT_KEY,
    };
    use std::sync::{Arc, Mutex};

    let seen_query: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let seen_q = Arc::clone(&seen_query);
    // 1_766_000_000 -> 2025-12-17 UTC.
    let t = 1_766_000_000.0;
    let mock = spawn_mock(
        Router::new()
            .route("/api/v3/simple/price", get(|| async { Json(json!({})) }))
            .route(
                "/v2/rates",
                get(move |uri: Uri| {
                    let seen_q = Arc::clone(&seen_q);
                    async move {
                        *seen_q.lock().unwrap() = uri.query().map(str::to_owned);
                        // Include malformed non-fiat rows (null/0 rate, bad date) to prove
                        // non-ISO rows are skipped before checking rate or date.
                        Json(json!([
                            {"date":"2025-12-17","base":"USD","quote":"EUR","rate":0.92},
                            {"date":"2025-12-15","base":"USD","quote":"JPY","rate":155.0},
                            {"date":"2025-12-07","base":"USD","quote":"KWD","rate":0.31},
                            {"date":"2025-12-17","base":"USD","quote":"BTC","rate":null},
                            {"date":"2025-12-17","base":"USD","quote":"ETH","rate":0},
                            {"date":"not-a-date","base":"USD","quote":"XAU","rate":null},
                            {"date":"2025-12-17","base":"USD","quote":"XAG","rate":0.03},
                            {"date":"2025-12-17","base":"USD","quote":"CMD","rate":1.0},
                            {"date":"2025-12-17","base":"USD","quote":"CNH","rate":7.2},
                            {"date":"2025-12-17","base":"USD","quote":"XDR","rate":0.75},
                            {"date":"2025-12-18","base":"USD","quote":"GBP","rate":0.79},
                            {"date":"2025-12-06","base":"USD","quote":"CHF","rate":0.88}
                        ]))
                    }
                }),
            ),
    )
    .await;

    let rates = LiveRates::new();
    rates
        .refresh_at(
            &HttpClient::default(),
            &EndpointOverrides::new()
                .with_base(OVERRIDE_CRYPTO_KEY, &mock)
                .with_base(OVERRIDE_FIAT_KEY, &mock),
            t,
        )
        .await;

    assert_eq!(
        seen_query.lock().unwrap().as_deref(),
        Some("base=USD&date=2025-12-17")
    );
    let snap = rates.cache_snapshot();
    assert_eq!(snap.fiat.get("USD"), Some(&1.0));
    assert_eq!(snap.fiat.get("EUR"), Some(&0.92));
    assert_eq!(snap.fiat.get("JPY"), Some(&155.0));
    assert_eq!(snap.fiat.get("KWD"), Some(&0.31));
    for forbidden in [
        "BTC", "ETH", "XAU", "XAG", "CMD", "CNH", "XDR", "GBP", "CHF",
    ] {
        assert!(
            !snap.fiat.contains_key(forbidden),
            "{forbidden} must never enter server fiat cache"
        );
    }

    // Future-only or stale-only payload keeps last known fiat rates and clock untouched.
    let bad_mock = spawn_mock(
        Router::new()
            .route("/api/v3/simple/price", get(|| async { Json(json!({})) }))
            .route(
                "/v2/rates",
                get(|| async {
                    Json(json!([
                        {"date":"2025-12-18","base":"USD","quote":"EUR","rate":0.50},
                        {"date":"2025-11-01","base":"USD","quote":"JPY","rate":100.0}
                    ]))
                }),
            ),
    )
    .await;
    rates
        .refresh_at(
            &HttpClient::default(),
            &EndpointOverrides::new()
                .with_base(OVERRIDE_CRYPTO_KEY, &bad_mock)
                .with_base(OVERRIDE_FIAT_KEY, &bad_mock),
            t + 900.0,
        )
        .await;
    let preserved = rates.cache_snapshot();
    assert_eq!(preserved.fiat, snap.fiat);
    assert_eq!(preserved.fiat_last_fetch, t);
}

#[tokio::test]
async fn frankfurter_v2_daily_rates_prefers_ecb_falls_back_cleanly_and_enforces_gaps() {
    use cashpilot_server_jobs::jobs::exchange_rates::DailyFiatError::{Unavailable, UnknownFiat};
    use std::sync::{Arc, Mutex};

    let seen_urls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_ref = Arc::clone(&seen_urls);
    let mock = spawn_mock(Router::new().route(
        "/v2/rates",
        get(move |uri: axum::http::Uri| {
            let seen_ref = Arc::clone(&seen_ref);
            async move {
                let q = uri.query().unwrap_or_default().to_owned();
                seen_ref.lock().unwrap().push(q.clone());
                let is_ecb = q.contains("providers=ECB");

                // EUR: served directly by ECB (never hits blended).
                if q.contains("quotes=EUR") && is_ecb {
                    return Json(json!([
                        {"date":"2025-12-24","base":"USD","quote":"EUR","rate":0.90},
                        {"date":"2025-12-29","base":"USD","quote":"EUR","rate":0.91},
                        {"date":"2026-01-02","base":"USD","quote":"EUR","rate":0.92}
                    ]))
                    .into_response();
                }
                // KWD: ECB returns empty 200 []; blended covers the range.
                if q.contains("quotes=KWD") {
                    if is_ecb {
                        return Json(json!([])).into_response();
                    }
                    return Json(json!([
                        {"date":"2025-12-31","base":"USD","quote":"KWD","rate":0.308}
                    ]))
                    .into_response();
                }
                // XPF: ECB fails coverage (stale 2025-12-20 > 10 days before Jan 1),
                // so it falls back to blended which returns 2025-12-31 carry-forward.
                if q.contains("quotes=XPF") {
                    if is_ecb {
                        return Json(json!([
                            {"date":"2025-12-20","base":"USD","quote":"XPF","rate":100.0}
                        ]))
                        .into_response();
                    }
                    return Json(json!([
                        {"date":"2025-12-31","base":"USD","quote":"XPF","rate":101.62}
                    ]))
                    .into_response();
                }
                // ARS: 422 on both ECB and blended -> UnknownFiat.
                if q.contains("quotes=ARS") {
                    return (
                        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                        Json(json!({"status":422,"message":"invalid currency: ARS"})),
                    )
                        .into_response();
                }
                // BIF: 404 on both -> UnknownFiat.
                if q.contains("quotes=BIF") {
                    return (axum::http::StatusCode::NOT_FOUND, Json(json!({}))).into_response();
                }
                // CLP: empty 200 [] on both ECB and blended -> UnknownFiat (400, not 502).
                if q.contains("quotes=CLP") {
                    return Json(json!([])).into_response();
                }
                // CHF: future quote -> Unavailable without fallback.
                if q.contains("quotes=CHF") {
                    return Json(json!([
                        {"date":"2026-01-02","base":"USD","quote":"CHF","rate":0.88}
                    ]))
                    .into_response();
                }
                // AOA: quote too old (>10 days before start) -> Uncovered -> UnknownFiat.
                if q.contains("quotes=AOA") {
                    return Json(json!([
                        {"date":"2025-12-20","base":"USD","quote":"AOA","rate":918.0}
                    ]))
                    .into_response();
                }
                // CAD: internal 11-day gap (Dec 24 -> Jan 4) -> Uncovered -> UnknownFiat.
                if q.contains("quotes=CAD") {
                    return Json(json!([
                        {"date":"2025-12-24","base":"USD","quote":"CAD","rate":1.35},
                        {"date":"2026-01-04","base":"USD","quote":"CAD","rate":1.36}
                    ]))
                    .into_response();
                }
                // AUD: tail 11-day gap (only Dec 24 for Dec 24..Jan 4) -> Uncovered -> UnknownFiat.
                if q.contains("quotes=AUD") {
                    return Json(json!([
                        {"date":"2025-12-24","base":"USD","quote":"AUD","rate":1.52}
                    ]))
                    .into_response();
                }
                // XCG: blended series starts 2025-03-31; range starting earlier is Uncovered -> UnknownFiat.
                if q.contains("quotes=XCG") {
                    if is_ecb {
                        return Json(json!([])).into_response();
                    }
                    return Json(json!([
                        {"date":"2025-03-31","base":"USD","quote":"XCG","rate":1.79},
                        {"date":"2025-04-04","base":"USD","quote":"XCG","rate":1.79}
                    ]))
                    .into_response();
                }
                // NZD: ECB empty, blended returns bad JSON -> Unavailable.
                if q.contains("quotes=NZD") {
                    if is_ecb {
                        return Json(json!([])).into_response();
                    }
                    return (axum::http::StatusCode::OK, "not-json").into_response();
                }
                // SEK: ECB answers 503 while blended would succeed -> Unavailable, no blended request.
                if q.contains("quotes=SEK") {
                    if is_ecb {
                        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                            .into_response();
                    }
                    return Json(json!([
                        {"date":"2025-12-31","base":"USD","quote":"SEK","rate":10.5}
                    ]))
                    .into_response();
                }
                (axum::http::StatusCode::BAD_REQUEST, Json(json!({}))).into_response()
            }
        }),
    ))
    .await;

    let rates = cashpilot_server_jobs::LiveRates::with_provider(
        HttpClient::default(),
        EndpointOverrides::new().with_base("exchange_rates_fiat", mock),
    );
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
    let day = |y, m, d| {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .signed_duration_since(epoch)
            .num_days()
    };
    let mar1_2025 = day(2025, 3, 1);
    let apr5_2025 = day(2025, 4, 5);
    let dec24 = day(2025, 12, 24);
    let jan1 = day(2026, 1, 1);
    let jan4 = day(2026, 1, 4);

    // Non-ISO codes (crypto, metals, SDR, retired, invented) fail BEFORE any HTTP request.
    for non_fiat in ["BTC", "ETH", "XAU", "XAG", "XDR", "CNH", "BGN", "ZZZ"] {
        assert_eq!(
            rates.fetch_daily_fiat_on_demand(non_fiat, jan1, jan1).await,
            Err(UnknownFiat),
            "{non_fiat} must fail before HTTP"
        );
    }
    assert!(
        seen_urls.lock().unwrap().is_empty(),
        "non-ISO fiat must not trigger HTTP requests"
    );

    // EUR uses ECB directly (real 5-day Christmas gap passes, blended never called).
    seen_urls.lock().unwrap().clear();
    let eur = rates
        .fetch_daily_fiat_on_demand("EUR", dec24, jan4)
        .await
        .unwrap();
    assert_eq!(eur.get(&dec24), Some(&0.90));
    assert_eq!(
        *seen_urls.lock().unwrap(),
        vec!["base=USD&quotes=EUR&from=2025-12-24&to=2026-01-04&providers=ECB".to_owned()]
    );

    // KWD falls back from empty ECB to blended cleanly.
    seen_urls.lock().unwrap().clear();
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("KWD", jan1, jan1).await,
        Ok([(jan1 - 1, 0.308)].into_iter().collect())
    );
    assert_eq!(
        *seen_urls.lock().unwrap(),
        vec![
            "base=USD&quotes=KWD&date=2026-01-01&providers=ECB".to_owned(),
            "base=USD&quotes=KWD&date=2026-01-01".to_owned(),
        ]
    );

    // XPF: stale ECB quote (>10d) falls back to blended 2025-12-31 carry-forward.
    seen_urls.lock().unwrap().clear();
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("XPF", jan1, jan1).await,
        Ok([(jan1 - 1, 101.62)].into_iter().collect())
    );
    assert_eq!(
        *seen_urls.lock().unwrap(),
        vec![
            "base=USD&quotes=XPF&date=2026-01-01&providers=ECB".to_owned(),
            "base=USD&quotes=XPF&date=2026-01-01".to_owned(),
        ]
    );
    // 422, 404, and empty 200 [] all map to UnknownFiat.
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("ARS", jan1, jan1).await,
        Err(UnknownFiat)
    );
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("BIF", jan1, jan1).await,
        Err(UnknownFiat)
    );
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("CLP", jan1, jan1).await,
        Err(UnknownFiat)
    );
    // Uncovered blended ranges (>10-day gaps, pre-inception XCG) map to UnknownFiat (400),
    // never "try again later" forever.
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("AOA", jan1, jan1).await,
        Err(UnknownFiat)
    );
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("CAD", dec24, jan4).await,
        Err(UnknownFiat)
    );
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("AUD", dec24, jan4).await,
        Err(UnknownFiat)
    );
    assert_eq!(
        rates
            .fetch_daily_fiat_on_demand("XCG", mar1_2025, apr5_2025)
            .await,
        Err(UnknownFiat)
    );
    // Future quote and bad JSON stay Unavailable (502).
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("CHF", jan1, jan1).await,
        Err(Unavailable)
    );
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("NZD", jan1, jan1).await,
        Err(Unavailable)
    );
    // ECB 5xx while blended would succeed must return Unavailable without sending a blended request.
    seen_urls.lock().unwrap().clear();
    assert_eq!(
        rates.fetch_daily_fiat_on_demand("SEK", jan1, jan1).await,
        Err(Unavailable)
    );
    assert_eq!(
        *seen_urls.lock().unwrap(),
        vec!["base=USD&quotes=SEK&date=2026-01-01&providers=ECB".to_owned()]
    );
}
