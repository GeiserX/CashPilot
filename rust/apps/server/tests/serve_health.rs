use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use cashpilot_config::secrets::Secret;
use cashpilot_scheduler::{Clock, Config as SchedulerConfig, Job, Outcome, Restored, Run};
use cashpilot_scheduler_runtime::{Failed, Jobs, Stamp, Stamps, Step, driver_with_steps};
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

struct FakeJobs;

impl Jobs for FakeJobs {
    async fn step(&self, _step: Step) -> Result<(), Failed> {
        Ok(())
    }

    async fn run(&self, run: Run) -> Outcome {
        if run.job == Job::Collect {
            Outcome::Collection {
                configured: 1,
                platforms_ok: 1,
            }
        } else {
            Outcome::Success
        }
    }
}

struct FakeStamps;

impl Stamps for FakeStamps {
    async fn restore(&self) -> Restored {
        Restored::default()
    }

    async fn save(&self, _stamp: Stamp) -> Result<(), Failed> {
        Ok(())
    }
}

async fn get_health(app: &axum::Router) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    (status, body)
}

/// Finding 1: `/api/health` must report real 3.x scheduler state and collection age
/// (no collection yet within/past window, fresh after collection, stale collection, scheduler gone).
#[tokio::test]
async fn health_reflects_scheduler_state_and_collection_age() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);

    let clock_state = Arc::new(Mutex::new(Clock {
        wall: Duration::from_secs(1_700_000_000),
        monotonic: Duration::from_secs(10),
    }));
    let clock_reader = {
        let state = Arc::clone(&clock_state);
        move || *state.lock().unwrap()
    };

    // 1-minute interval -> 3.x stale_after = 2.5 * 1 * 60 = 150 seconds.
    let sched_cfg = SchedulerConfig {
        collection_interval_minutes: NonZeroU32::new(1).unwrap(),
        collection_timeout: Some(Duration::from_secs(30)),
        updates_enabled: false,
        enabled_jobs: Some(&[Job::Collect]),
    };

    let (handle, owner) = driver_with_steps(sched_cfg, &[], FakeJobs, FakeStamps, clock_reader);
    let owner_task = tokio::spawn(owner);
    // Ensure scheduler loop is live.
    assert!(handle.snapshot().await.is_ok());

    let routers = build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new("health-test-secret-key-0123456789abcdef"),
        bearer: BearerKeys {
            readonly: None,
            admin: None,
            fleet: None,
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 1,
        trusted_proxy: false,
        scheduler: Some(handle.clone()),
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    let app = routers.ui;

    // 1. No collection yet, within 2.5 * 1m = 150s window -> 200 ok (3.x parity: boot sets stamp).
    let (status, body) = get_health(&app).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"status": "ok"}));

    // 2. No collection yet, clock advances 151s (> 150s) -> 503 degraded with exact 3.x message.
    {
        let mut c = clock_state.lock().unwrap();
        c.monotonic += Duration::from_secs(151);
        c.wall += Duration::from_secs(151);
    }
    let (status, body) = get_health(&app).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "stale before first collection must be 503, got {body}"
    );
    assert_eq!(
        body,
        json!({
            "status": "degraded",
            "problems": ["no collection completed in 2 minutes"]
        })
    );

    // 3. Complete a collection -> resets last_finished_monotonic -> back to 200 ok.
    let _ = handle.collect_now().await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = handle.snapshot().await.unwrap();
        if snap.health.collected && snap.active.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "manual collection did not complete"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (status, body) = get_health(&app).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "fresh collection must be 200: {body}"
    );
    assert_eq!(body, json!({"status": "ok"}));

    // 4. Stale collection after a completed run (200s > 150s) -> 503 degraded.
    {
        let mut c = clock_state.lock().unwrap();
        c.monotonic += Duration::from_secs(200);
        c.wall += Duration::from_secs(200);
    }
    let (status, body) = get_health(&app).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "stale collection must be 503, got {body}"
    );
    assert_eq!(
        body,
        json!({
            "status": "degraded",
            "problems": ["no collection completed in 3 minutes"]
        })
    );

    // 5. Scheduler stopped / gone -> 503 degraded with "scheduler stopped".
    handle.shutdown();
    let _ = owner_task.await.unwrap();
    let (status, body) = get_health(&app).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "stopped scheduler must be 503, got {body}"
    );
    assert_eq!(body["status"], json!("degraded"));
    let problems = body["problems"].as_array().expect("problems array");
    assert!(
        problems.iter().any(|p| p == "scheduler stopped"),
        "expected 'scheduler stopped' in problems, got {problems:?}"
    );
}
