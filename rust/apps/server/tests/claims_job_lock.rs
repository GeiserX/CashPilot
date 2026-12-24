//! Integration test verifying that `ClaimsTick` and the HTTP reward routes
//! (`POST /api/claims/{slug}/claim` and `POST /api/claims/{slug}/auto`) share
//! one process-wide `claim_lock` so concurrent requests send at most one POST
//! and turning auto-claim off waits for an in-flight claim attempt.

use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{
    Extension, Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient, login_fingerprint};
use cashpilot_config::{Env, ServerSettings, secrets::Secret};
use cashpilot_scheduler::Outcome;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{
    ServerJobs,
    jobs::claims_tick::{
        ClaimAction, ClaimAdapterFuture, ClaimAdapterRunner, ClaimStepOutcome,
        run_claims_tick_with_jitter,
    },
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use rusqlite::params;
use serde_json::json;
use tokio::sync::Notify;
use tower::ServiceExt;

fn build_app(
    dir: &std::path::Path,
    now: chrono::DateTime<Utc>,
) -> (Arc<ServerStore>, ServerJobs, Router, String) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO users (id, username, password, role) VALUES (1, 'owner', 'hash', 'owner')",
                [],
            )
        })
        .unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    let admin_key = "test-owner-admin-key-claims-lock";
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
        bearer: BearerKeys {
            admin: Some(Secret::new(admin_key)),
            readonly: None,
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
        fixed_now: Some(now),
    })
    .unwrap();
    let ui = routers
        .ui
        .layer(Extension(jobs.fleet.clone()))
        .layer(Extension(jobs.updates.clone()));
    (store, jobs, ui, admin_key.to_owned())
}

#[tokio::test]
async fn claim_button_auto_off_and_claims_tick_share_one_lock_and_send_one_post() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    let (store, jobs, app, admin_key) = build_app(dir.path(), now);

    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-lock', 'running')",
                [],
            )
        })
        .unwrap();
    store
        .set_config("mysterium_email", "owner@example.com")
        .unwrap();
    store
        .set_config("mysterium_password", "myst-pass-1")
        .unwrap();
    let cfg = store.get_all_config().unwrap();
    let fp = login_fingerprint("mysterium", &cfg).unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT OR REPLACE INTO claim_state
                 (slug, auto_enabled, enabled_at, paused, failures, posts, login_fp)
                 VALUES ('mysterium', 1, '2026-06-01T00:00:00Z', NULL, 0, 0, ?1)",
                params![fp],
            )
        })
        .unwrap();

    // Job pauses inside `claim_lock` during POST /claim so we can fire both
    // `POST /api/claims/mysterium/auto` (off) and `POST /api/claims/mysterium/claim`
    // concurrently and prove they wait on the SAME lock and send at most ONE POST total.
    let entered_claim = Arc::new(Notify::new());
    let release_claim = Arc::new(Notify::new());
    let posts_sent = Arc::new(AtomicUsize::new(0));

    struct BlockingClaimRunner {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        posts: Arc<AtomicUsize>,
    }
    impl ClaimAdapterRunner for BlockingClaimRunner {
        fn run(
            &self,
            _slug: String,
            action: ClaimAction,
            _config: BTreeMap<String, String>,
        ) -> ClaimAdapterFuture {
            if action == ClaimAction::Status {
                Box::pin(async {
                    ClaimStepOutcome {
                        result: "due".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: None,
                        retry_after_secs: None,
                    }
                })
            } else {
                let entered = self.entered.clone();
                let release = self.release.clone();
                let posts = self.posts.clone();
                Box::pin(async move {
                    posts.fetch_add(1, Ordering::SeqCst);
                    entered.notify_one();
                    release.notified().await;
                    ClaimStepOutcome {
                        result: "claimed".into(),
                        amount: Some(1.0),
                        currency: Some("MYST".into()),
                        detail: String::new(),
                        posts: Some(1),
                        retry_after_secs: None,
                    }
                })
            }
        }
    }

    let runner = Arc::new(BlockingClaimRunner {
        entered: entered_claim.clone(),
        release: release_claim.clone(),
        posts: posts_sent.clone(),
    });
    let jobs_c = jobs.clone();
    let runner_c = runner.clone();
    let job_task = tokio::spawn(async move {
        run_claims_tick_with_jitter(&jobs_c, now, runner_c.as_ref(), Some(0.0)).await
    });

    // Wait until the job is inside `claim_lock` holding POST /claim.
    tokio::time::timeout(Duration::from_secs(5), entered_claim.notified())
        .await
        .expect("job should enter POST /claim");

    // 1. Fire `POST /api/claims/mysterium/auto` `{enabled: false}` while the job holds the lock.
    let app_off = app.clone();
    let key_off = admin_key.clone();
    let mut off_task = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::PUT)
            .uri("/api/claims/mysterium/auto")
            .header(header::AUTHORIZATION, format!("Bearer {key_off}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"enabled": false}).to_string()))
            .unwrap();
        app_off.oneshot(req).await.unwrap()
    });

    // Must NOT finish while the job still holds `claim_lock`!
    if let Ok(early) = tokio::time::timeout(Duration::from_millis(120), &mut off_task).await {
        let resp = early.unwrap();
        panic!(
            "auto-claim off must wait for the job's claim_lock instead of answering immediately (got status {})",
            resp.status()
        );
    }

    // 2. Also fire the Claim button concurrently while the job holds `claim_lock`.
    let app_claim = app.clone();
    let key_claim = admin_key.clone();
    let claim_task = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/claims/mysterium/claim")
            .header(header::AUTHORIZATION, format!("Bearer {key_claim}"))
            .body(Body::empty())
            .unwrap();
        app_claim.oneshot(req).await.unwrap()
    });

    // Release the job's POST /claim.
    release_claim.notify_one();

    assert_eq!(job_task.await.unwrap(), Outcome::Success);
    let off_resp = off_task.await.unwrap();
    assert_eq!(off_resp.status(), StatusCode::OK);
    let claim_resp = claim_task.await.unwrap();
    // Because the job already claimed this month while holding the shared lock, the button
    // sees the window is satisfied and refuses with 409 without sending a second POST!
    assert_eq!(claim_resp.status(), StatusCode::CONFLICT);
    assert_eq!(
        posts_sent.load(Ordering::SeqCst),
        1,
        "concurrent Claim button and ClaimsTick must send exactly ONE POST"
    );
}
