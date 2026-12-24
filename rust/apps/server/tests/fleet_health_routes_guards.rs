//! HTTP route integration tests for fleet & health job coordination:
//! - `/api/health` uses a dedicated read-only SQLite connection and answers in < 1s even when
//!   the shared `ServerStore` mutex is held for 3s, while turning unhealthy on a broken DB.
//! - `PUT /api/notifications` updates live `FleetHealthState` preferences immediately.
//! - Real HTTP `Stop` (both direct and proxied) pressed while `WindowedSignals` waits for a
//!   log response leaves both copies stopped with zero auto-restarts.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use axum::{
    Extension, Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    routing::post,
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings, secrets::Secret};
use cashpilot_scheduler::{Config as SchedulerConfig, Outcome};
use cashpilot_scheduler_runtime::{driver_with_steps, system_clock};
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{
    ServerJobs, ServerStoreStamps, WorkerCaller, WorkerJsonFuture, WorkerRestartFuture,
    jobs::windowed_signals::run_windowed_signals_at,
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::Utc;
use rusqlite::params;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;

fn build_test_app(
    dir: &std::path::Path,
    scheduler: Option<cashpilot_scheduler_runtime::Handle>,
) -> (Arc<ServerStore>, ServerJobs, Router, String) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    let admin_key = "test-owner-admin-key-1234567890";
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
        scheduler,
        rates: Some(jobs.rates.clone()),
        fixed_now: None,
    })
    .unwrap();
    let ui = routers
        .ui
        .layer(Extension(jobs.fleet.clone()))
        .layer(Extension(jobs.updates.clone()));
    (store, jobs, ui, admin_key.to_owned())
}

#[tokio::test]
async fn health_does_not_wait_for_shared_store_lock_and_detects_broken_db() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    let stamps = ServerStoreStamps::new((*store).clone());
    let cfg = SchedulerConfig {
        enabled_jobs: Some(&[]),
        updates_enabled: false,
        ..SchedulerConfig::default()
    };
    let (handle, owner) = driver_with_steps(cfg, &[], jobs.clone(), stamps, system_clock());
    let owner_task = tokio::spawn(owner);
    assert!(handle.snapshot().await.is_ok());

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("test-secret-key-0123456789abcdef0123456789abcdef"),
        bearer: BearerKeys {
            admin: None,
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
        scheduler: Some(handle.clone()),
        rates: Some(jobs.rates.clone()),
        fixed_now: None,
    })
    .unwrap();
    let ui = routers.ui;

    // Hold the shared ServerStore mutex for 3 seconds on a blocking thread.
    let started_lock = Arc::new(Notify::new());
    let started_bg = started_lock.clone();
    let store_bg = store.clone();
    let holder = tokio::task::spawn_blocking(move || {
        store_bg.with_connection(|_conn| {
            started_bg.notify_one();
            std::thread::sleep(Duration::from_secs(3));
        });
    });
    started_lock.notified().await;

    let t0 = Instant::now();
    let resp = ui
        .clone()
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let elapsed = t0.elapsed();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        elapsed < Duration::from_secs(1),
        "/api/health must answer in < 1s while shared store lock is held for 3s, took {elapsed:?}"
    );
    holder.await.unwrap();

    // Corrupt/break DB by dropping `config`: `/api/health` must report unhealthy (503).
    store
        .with_connection(|conn| conn.execute_batch("DROP TABLE config;"))
        .unwrap();
    let resp_broken = ui
        .oneshot(Request::get("/api/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        resp_broken.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "/api/health must turn unhealthy when database is broken"
    );
    handle.shutdown();
    let _ = owner_task.await;
}

#[tokio::test]
async fn put_notifications_updates_live_fleet_prefs_without_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (_store, jobs, ui, admin_key) = build_test_app(dir.path(), None);

    // Default quiet hours are 21:00..09:00, so 14:00 is NOT in quiet hours initially.
    let afternoon = cashpilot_notifications::LocalTime::new(0, 14, 0).unwrap();
    assert!(
        !jobs.fleet.notification_prefs().in_quiet_hours(afternoon),
        "14:00 must not be in default quiet hours"
    );

    // Save non-default quiet hours (13:00..15:00) via PUT /api/notifications.
    let body = json!({
        "quiet": { "on": true, "from": "13:00", "to": "15:00", "let_through": "none" }
    })
    .to_string();
    let resp = ui
        .oneshot(
            Request::builder()
                .method(Method::PUT)
                .uri("/api/notifications")
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Live FleetHealthState must reflect the non-default saved preferences immediately without restart.
    let prefs = jobs.fleet.notification_prefs();
    assert!(
        prefs.in_quiet_hours(afternoon),
        "saving non-default quiet window 13:00..15:00 must update live FleetHealthState immediately"
    );
}

type RestartRecord = (i64, String, i64, Option<i64>);

struct BarrierWorkerCaller {
    entered_logs: Arc<Notify>,
    release_logs: Arc<Notify>,
    logs_calls: Arc<AtomicUsize>,
    logs_resp: Value,
    restarts: Arc<Mutex<Vec<RestartRecord>>>,
}

impl WorkerCaller for BarrierWorkerCaller {
    fn get_json(
        &self,
        _worker_id: i64,
        _path: String,
        _query: Vec<(String, String)>,
        _timeout: Duration,
    ) -> WorkerJsonFuture {
        let entered = self.entered_logs.clone();
        let release = self.release_logs.clone();
        let calls = self.logs_calls.clone();
        let resp = self.logs_resp.clone();
        Box::pin(async move {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                entered.notify_one();
                release.notified().await;
            }
            Ok(resp)
        })
    }

    fn restart_copy(
        &self,
        worker_id: i64,
        slug: String,
        instance: i64,
        proxy_id: Option<i64>,
    ) -> WorkerRestartFuture {
        self.restarts
            .lock()
            .unwrap()
            .push((worker_id, slug, instance, proxy_id));
        Box::pin(async { Ok(()) })
    }
}

fn non_loopback_local_ip() -> std::net::IpAddr {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    let _ = sock.connect("192.0.2.1:80");
    sock.local_addr().unwrap().ip()
}

#[tokio::test]
async fn http_stop_direct_and_proxied_blocks_inflight_windowed_auto_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, ui, admin_key) = build_test_app(dir.path(), None);

    // Spawn mock worker HTTP server on the box's private LAN IP (so SSRF policy accepts it).
    // Each stop takes a moment; the finish time is noted.
    let finished = Arc::new(Mutex::new(Vec::<f64>::new()));
    let slow_stop = |finished: Arc<Mutex<Vec<f64>>>| {
        post(move || {
            let finished = finished.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(60)).await;
                let at = Utc::now().timestamp_millis() as f64 / 1000.0;
                finished.lock().unwrap().push(at);
                (StatusCode::OK, axum::Json(json!({"status": "stopped"})))
            }
        })
    };
    let mock_worker = Router::new()
        .route(
            "/api/containers/proxybase/stop",
            slow_stop(finished.clone()),
        )
        .route("/api/proxied/proxybase/7/stop", slow_stop(finished.clone()));
    let listener = TcpListener::bind((non_loopback_local_ip(), 0))
        .await
        .unwrap();
    let worker_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, mock_worker).await.unwrap();
    });
    let worker_url = format!("http://{worker_addr}");

    let now = Utc::now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let containers = json!([
        {"slug": "proxybase", "name": "cashpilot-proxybase", "status": "running", "deployed_by": "worker", "instance": 1}
    ])
    .to_string();
    let sys_info = json!({
        "docker_available": true,
        "routes_read": true,
        "features": ["proxy_tunnel"],
        "proxied": [
            {"slug": "proxybase", "proxy_id": 7, "status": "running", "held": false}
        ]
    })
    .to_string();
    let enc_key = store.fernet().encrypt_value("worker-secret-key").unwrap();
    let def_enc = store
        .fernet()
        .encrypt_value(r#"{"name":"p7","kind":"socks5","host":"1.2.3.4","port":1080}"#)
        .unwrap();
    let wid: i64 = store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info, api_key_enc, key_confirmed)
                 VALUES ('box-stop', ?1, 'cid-stop', 'online', ?2, ?3, '[]', ?4, ?5, 1)",
                params![worker_url, hb, containers, sys_info, enc_key],
            )?;
            let wid = c.last_insert_rowid();
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (7, ?1, '{}')",
                [&def_enc],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap) VALUES (7, ?1, 'proxybase', 0)",
                [wid],
            )?;
            Ok::<i64, rusqlite::Error>(wid)
        })
        .unwrap();

    // Build matching restart logs for proxybase.
    let pb = jobs.catalog.get("proxybase").expect("proxybase in catalog");
    let sig = pb.data()["docker"]["health_signals"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["restart"] == json!(true)))
        .expect("proxybase restart signal");
    let pat = sig["pattern"].as_str().unwrap();
    let min_m = sig["min_matches"].as_i64().unwrap_or(1).max(1) as usize;
    let fake_logs = vec![pat.replace(".*", " ").replace("\\s+", " "); min_m + 1].join("\n");

    let entered_logs = Arc::new(Notify::new());
    let release_logs = Arc::new(Notify::new());
    let restarts = Arc::new(Mutex::new(Vec::new()));
    let caller = Arc::new(BarrierWorkerCaller {
        entered_logs: entered_logs.clone(),
        release_logs: release_logs.clone(),
        logs_calls: Arc::new(AtomicUsize::new(0)),
        logs_resp: json!({"filtered": true, "logs": fake_logs}),
        restarts: restarts.clone(),
    });
    let _ = jobs.worker_caller.set(caller);

    // Start WindowedSignals sweep; it will pause inside the first log read.
    let jobs_bg = jobs.clone();
    let listed_at = Utc::now().timestamp_millis() as f64 / 1000.0;
    let sweep = tokio::spawn(async move { run_windowed_signals_at(&jobs_bg, listed_at).await });
    entered_logs.notified().await;

    // While the sweep waits for logs, owner presses Stop on BOTH direct and proxied copies via HTTP!
    let resp_direct = ui
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/services/proxybase/stop?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let d_status = resp_direct.status();
    let d_body = axum::body::to_bytes(resp_direct.into_body(), 65536)
        .await
        .unwrap();
    assert_eq!(
        d_status,
        StatusCode::OK,
        "direct stop failed: {}",
        String::from_utf8_lossy(&d_body)
    );

    let resp_proxied = ui
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/proxies/7/copies/{wid}/proxybase/stop"))
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let p_status = resp_proxied.status();
    let p_body = axum::body::to_bytes(resp_proxied.into_body(), 65536)
        .await
        .unwrap();
    assert_eq!(
        p_status,
        StatusCode::OK,
        "proxied stop failed: {}",
        String::from_utf8_lossy(&p_body)
    );

    // The mark carries the end of the stop: a heartbeat in between still says "running".
    {
        let finished = finished.lock().unwrap().clone();
        let g = jobs.fleet.inner.lock().unwrap();
        for (copy, done) in [
            (1, finished[0]),
            (
                cashpilot_server_jobs::jobs::windowed_signals::PROXIED_COPY_KEY + 7,
                finished[1],
            ),
        ] {
            let mark = g.owner_stopped_at[&("proxybase".to_owned(), wid, copy)];
            assert!(
                mark >= done,
                "copy {copy}: mark {mark} is before the end {done}"
            );
        }
    }

    // Release the log read: WindowedSignals must NOT auto-restart either copy!
    release_logs.notify_one();
    assert_eq!(sweep.await.unwrap(), Outcome::Success);
    assert!(
        restarts.lock().unwrap().is_empty(),
        "HTTP Stop during log read must prevent auto-restart for both direct and proxied copies, got: {:?}",
        restarts.lock().unwrap()
    );
}

#[tokio::test]
async fn proxied_stop_waits_for_shared_copy_lock_and_cap_release_records_approval() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, ui, admin_key) = build_test_app(dir.path(), None);

    // Mock worker that returns 409 deploy_target_changed on start-checked and 200 on stop.
    let stop_hits = Arc::new(AtomicUsize::new(0));
    let stop_hits_srv = stop_hits.clone();
    let ip = non_loopback_local_ip();
    let listener = TcpListener::bind((ip, 0)).await.unwrap();
    let worker_url = format!("http://{}", listener.local_addr().unwrap());
    let mock_worker = Router::new()
        .route(
            "/api/proxied/{slug}/{pid}/start-checked",
            post(|| async {
                (
                    StatusCode::CONFLICT,
                    axum::Json(json!({
                        "detail": {
                            "error": "deploy_target_changed",
                            "current_container": "a".repeat(64),
                            "message": "container changed"
                        }
                    })),
                )
            }),
        )
        .route(
            "/api/proxied/{slug}/{pid}/stop",
            post(move || {
                let hits = stop_hits_srv.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, axum::Json(json!({"status": "stopped"})))
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_worker).await;
    });

    let enc_key = store.fernet().encrypt_value("worker-secret-key").unwrap();
    let wid: i64 = store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, api_key_enc, key_confirmed, system_info)
                 VALUES ('cid-r3', 'box-r3', ?1, 'online', ?2, 1, '{\"features\":[\"proxy_tunnel\",\"checked_start\"]}')",
                params![worker_url, enc_key],
            )?;
            Ok::<_, rusqlite::Error>(c.last_insert_rowid())
        })
        .unwrap();
    let def = store
        .fernet()
        .encrypt_value(
            &json!({"name": "p19", "kind": "http", "host": "10.0.0.9", "port": 8080}).to_string(),
        )
        .unwrap();
    let state = json!({"capped_at": "2026-06-15T10:00:00Z", "used_bytes": 1000}).to_string();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (19, ?1, ?2)",
                params![def, state],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap)
                 VALUES (19, ?1, 'proxybase', 1)",
                params![wid],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    // 1. Cap reset calls release(), which gets 409 deploy_target_changed and must record approval needed.
    let reset_resp = ui
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/proxies/19/reset-usage")
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reset_resp.status(), StatusCode::OK);
    assert!(
        jobs.fleet
            .inner
            .lock()
            .unwrap()
            .proxy_start_needs_approval
            .contains(&(19, wid, "proxybase".to_owned())),
        "cap release 409 deploy_target_changed must record proxy_start_needs_approval"
    );

    // 2. Hold the shared proxied copy lock; HTTP Stop must wait until it is released,
    //    and once Stop succeeds it must clear proxy_start_needs_approval.
    let held_guard = cashpilot_server_jobs::fleet_state::proxied_copy_lock(19, wid, "proxybase")
        .lock_owned()
        .await;
    let ui_stop = ui.clone();
    let admin_stop = admin_key.clone();
    let stop_task = tokio::spawn(async move {
        ui_stop
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/proxies/19/copies/{wid}/proxybase/stop"))
                    .header(header::AUTHORIZATION, format!("Bearer {admin_stop}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        stop_hits.load(Ordering::SeqCst),
        0,
        "HTTP Stop must wait while shared proxied_copy_lock is held"
    );
    drop(held_guard);
    let stop_resp = stop_task.await.unwrap();
    assert_eq!(stop_resp.status(), StatusCode::OK);
    assert_eq!(stop_hits.load(Ordering::SeqCst), 1);
    assert!(
        !jobs
            .fleet
            .inner
            .lock()
            .unwrap()
            .proxy_start_needs_approval
            .contains(&(19, wid, "proxybase".to_owned())),
        "successful Stop must clear proxy_start_needs_approval"
    );
}

#[tokio::test]
async fn direct_stop_waits_for_windowed_signals_direct_copy_lock() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _jobs, app, admin_key) = build_test_app(dir.path(), None);

    // Mock worker that accepts POST /api/containers/proxybase/stop.
    let stop_hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = stop_hits.clone();
    let worker_app = Router::new().route(
        "/api/containers/proxybase/stop",
        post(move || {
            let h = hits_bg.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"status": "stopped"}))
            }
        }),
    );
    let listener = TcpListener::bind((non_loopback_local_ip(), 0))
        .await
        .unwrap();
    let worker_addr = listener.local_addr().unwrap();
    let worker_srv = tokio::spawn(async move {
        let _ = axum::serve(listener, worker_app).await;
    });

    let api_key_enc = store.fernet().encrypt_value("wk-direct-lock-key").unwrap();
    let hb = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let containers = json!([
        {"slug": "proxybase", "name": "cashpilot-proxybase", "status": "running", "deployed_by": "worker", "instance": 1}
    ])
    .to_string();
    let wid: i64 = store
        .with_connection(|c| -> rusqlite::Result<i64> {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, last_heartbeat, containers, apps, system_info, api_key_enc, key_confirmed)
                 VALUES ('cid-dir', 'box', ?1, 'online', ?2, ?3, '[]', '{\"docker_available\":true}', ?4, 1)",
                params![format!("http://{worker_addr}"), hb, containers, api_key_enc],
            )?;
            Ok(c.last_insert_rowid())
        })
        .unwrap();

    // Hold the EXACT shared_copy_lock that WindowedSignals uses around direct auto-restart.
    let guard = cashpilot_server_jobs::fleet_state::shared_copy_lock("proxybase", wid, 1)
        .lock_owned()
        .await;

    let app_c = app.clone();
    let key_c = admin_key.clone();
    let mut stop_task = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/api/services/proxybase/stop?worker_id={wid}"))
            .header(header::AUTHORIZATION, format!("Bearer {key_c}"))
            .body(Body::empty())
            .unwrap();
        app_c.oneshot(req).await.unwrap()
    });

    // Direct Stop must wait for the shared direct_copy_lock while it is held.
    assert!(
        tokio::time::timeout(Duration::from_millis(120), &mut stop_task)
            .await
            .is_err(),
        "direct Stop must wait on the shared direct_copy_lock"
    );
    assert_eq!(stop_hits.load(Ordering::SeqCst), 0);

    drop(guard);
    let resp = tokio::time::timeout(Duration::from_secs(5), stop_task)
        .await
        .expect("direct Stop should complete once direct_copy_lock is released")
        .unwrap();
    let status = resp.status();
    let body = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "direct Stop failed: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(stop_hits.load(Ordering::SeqCst), 1);
    worker_srv.abort();
}

#[tokio::test]
async fn bind_worker_caller_attaches_live_caller_and_worker_calls_ignore_http_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([
        ("DATA_DIR", dir.path().to_str().unwrap()),
        ("CASHPILOT_FLEET_DIR", dir.path().to_str().unwrap()),
        ("CASHPILOT_FLEET_API_KEY", "test-fleet-key-bind"),
    ]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );
    assert!(jobs.worker_caller.get().is_none());
    let shared_settings = jobs.settings.clone();
    cashpilot_server::listener::bind_worker_caller(&env, &shared_settings, store.clone(), &jobs)
        .expect("bind_worker_caller must succeed");
    assert!(
        jobs.worker_caller.get().is_some(),
        "bind_worker_caller must bind ServerWorkerCaller onto ServerJobs"
    );

    // Prove real worker calls bypass HTTP_PROXY even when a trap proxy is configured.
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_bg = trap_hits.clone();
    let trap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_addr = trap_listener.local_addr().unwrap();
    let trap_srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = trap_listener.accept().await {
            trap_bg.fetch_add(1, Ordering::SeqCst);
            let _ = tokio::io::AsyncWriteExt::write_all(
                &mut s,
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n",
            )
            .await;
        }
    });

    let worker_hits = Arc::new(AtomicUsize::new(0));
    let wh_bg = worker_hits.clone();
    let worker_app = Router::new().route(
        "/api/containers/proxybase/stop",
        post(move || {
            let h = wh_bg.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"status": "stopped"}))
            }
        }),
    );
    let w_listener = TcpListener::bind((non_loopback_local_ip(), 0))
        .await
        .unwrap();
    let w_addr = w_listener.local_addr().unwrap();
    let w_srv = tokio::spawn(async move {
        let _ = axum::serve(w_listener, worker_app).await;
    });

    let dir2 = tempfile::tempdir().unwrap();
    let (store2, _jobs2, app2, admin_key2) = build_test_app(dir2.path(), None);
    let api_key_enc = store2.fernet().encrypt_value("wk-noproxy-key").unwrap();
    let hb = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let wid: i64 = store2
        .with_connection(|c| -> rusqlite::Result<i64> {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, last_heartbeat, containers, apps, system_info, api_key_enc, key_confirmed)
                 VALUES ('cid-np', 'box-np', ?1, 'online', ?2, '[]', '[]', '{\"docker_available\":true}', ?3, 1)",
                params![format!("http://{w_addr}"), hb, api_key_enc],
            )?;
            Ok(c.last_insert_rowid())
        })
        .unwrap();

    // Set HTTP_PROXY to our trap proxy for the duration of this worker call.
    let prev_http = std::env::var_os("HTTP_PROXY");
    let prev_http_lo = std::env::var_os("http_proxy");
    unsafe {
        std::env::set_var("HTTP_PROXY", format!("http://{trap_addr}"));
        std::env::set_var("http_proxy", format!("http://{trap_addr}"));
    }
    let resp = app2
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/services/proxybase/stop?worker_id={wid}"))
                .header(header::AUTHORIZATION, format!("Bearer {admin_key2}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    unsafe {
        match prev_http {
            Some(v) => std::env::set_var("HTTP_PROXY", v),
            None => std::env::remove_var("HTTP_PROXY"),
        }
        match prev_http_lo {
            Some(v) => std::env::set_var("http_proxy", v),
            None => std::env::remove_var("http_proxy"),
        }
    }
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "worker calls must never use HTTP_PROXY"
    );
    assert_eq!(worker_hits.load(Ordering::SeqCst), 1);
    trap_srv.abort();
    w_srv.abort();
}

#[tokio::test]
async fn delete_worker_preserves_own_legacy_identity_and_ignores_other_box_legacy_row() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _jobs, app, admin_key) = build_test_app(dir.path(), None);
    let enc_own = store
        .fernet()
        .encrypt_value(&json!({"env": {"SPIDE_MACHINE_ID": "spide-box1"}}).to_string())
        .unwrap();
    let enc_other = store
        .fernet()
        .encrypt_value(&json!({"env": {"HONEYGAIN_DEVICE_NAME": "hg-box2"}}).to_string())
        .unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, containers)
                 VALUES (1, 'cid-1', 'box-1', '', 'offline', '[{\"slug\":\"spide\",\"container_id\":\"111111111111\"}]')",
                [],
            )?;
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, containers)
                 VALUES (2, 'cid-2', 'box-2', '', 'online', '[{\"slug\":\"honeygain\",\"container_id\":\"222222222222\"}]')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployments (slug, container_id, spec_encrypted)
                 VALUES ('spide', '111111111111aaaaaaaaaaaaaaaaaaaa', ?1)",
                params![enc_own],
            )?;
            c.execute(
                "INSERT INTO deployments (slug, container_id, spec_encrypted)
                 VALUES ('honeygain', '222222222222bbbbbbbbbbbbbbbbbbbb', ?1)",
                params![enc_other],
            )?;
            Ok(())
        })
        .unwrap();

    let resp = app
        .oneshot(
            Request::builder()
                .method(Method::DELETE)
                .uri("/api/workers/1")
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let rows: Vec<(String, String, String)> = store
        .with_connection(|c| -> rusqlite::Result<Vec<_>> {
            let mut stmt = c.prepare(
                "SELECT slug, name, value_encrypted FROM device_identities WHERE worker_id = 1",
            )?;
            let mut out = Vec::new();
            for r in stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (s, n, v) = r?;
                out.push((s, n, store.fernet().decrypt_value(&v).unwrap()));
            }
            Ok(out)
        })
        .unwrap();
    assert_eq!(
        rows,
        vec![(
            "spide".to_owned(),
            "SPIDE_MACHINE_ID".to_owned(),
            "spide-box1".to_owned()
        )],
        "deleting worker 1 must save worker 1's own legacy identity and never take worker 2's legacy row"
    );
}

#[tokio::test]
async fn routed_stop_via_proxy_route_matches_windowed_signals_identity_and_lock() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs, ui, admin_key) = build_test_app(dir.path(), None);

    let stop_hits = Arc::new(AtomicUsize::new(0));
    let stop_hits_routed = stop_hits.clone();
    let mock_worker = Router::new()
        .route(
            "/api/proxied/proxybase/7/stop",
            post(move || {
                let hits = stop_hits_routed.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, axum::Json(json!({"status": "stopped"})))
                }
            }),
        )
        .route(
            "/api/proxied/proxybase/8/stop",
            post(|| async { (StatusCode::OK, axum::Json(json!({"status": "stopped"}))) }),
        );
    let listener = TcpListener::bind((non_loopback_local_ip(), 0))
        .await
        .unwrap();
    let worker_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, mock_worker).await.unwrap();
    });
    let worker_url = format!("http://{worker_addr}");

    let now = Utc::now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let sys_info = json!({
        "docker_available": true,
        "routes_read": true,
        "features": ["proxy_tunnel"],
        "proxied": [
            {"slug": "proxybase", "proxy_id": 7, "status": "running", "held": false, "routed": true},
            {"slug": "proxybase", "proxy_id": 8, "status": "running", "held": false, "routed": false}
        ]
    })
    .to_string();
    let enc_key = store.fernet().encrypt_value("worker-secret-key").unwrap();
    let def7 = store
        .fernet()
        .encrypt_value(r#"{"name":"p7","kind":"socks5","host":"1.2.3.4","port":1080}"#)
        .unwrap();
    let def8 = store
        .fernet()
        .encrypt_value(r#"{"name":"p8","kind":"socks5","host":"1.2.3.5","port":1080}"#)
        .unwrap();
    let routed_spec = store
        .fernet()
        .encrypt_value(&json!({"route": {"proxy_id": 7}}).to_string())
        .unwrap();
    let wid: i64 = store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info, api_key_enc, key_confirmed)
                 VALUES ('box-routed', ?1, 'cid-routed', 'online', ?2, '[]', '[]', ?3, ?4, 1)",
                params![worker_url, hb, sys_info, enc_key],
            )?;
            let wid = c.last_insert_rowid();
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (7, ?1, '{}')",
                [&def7],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (8, ?1, '{}')",
                [&def8],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, runs_alone) VALUES (7, ?1, 'proxybase', 0, 1)",
                [wid],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, runs_alone) VALUES (8, ?1, 'proxybase', 0, 0)",
                [wid],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('proxybase', ?1, ?2)",
                params![wid, routed_spec],
            )?;
            Ok::<i64, rusqlite::Error>(wid)
        })
        .unwrap();

    // 1. Routed Stop via /api/proxies/7/copies/{wid}/proxybase/stop must block in-flight
    //    WindowedSignals auto-restart on copy key (proxybase, wid, 1) and record no cooldown.
    let pb = jobs.catalog.get("proxybase").expect("proxybase in catalog");
    let sig = pb.data()["docker"]["health_signals"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["restart"] == json!(true)))
        .expect("proxybase restart signal");
    let pat = sig["pattern"].as_str().unwrap();
    let min_m = sig["min_matches"].as_i64().unwrap_or(1).max(1) as usize;
    let fake_logs = vec![pat.replace(".*", " ").replace("\\s+", " "); min_m + 1].join("\n");

    let entered_logs = Arc::new(Notify::new());
    let release_logs = Arc::new(Notify::new());
    let restarts = Arc::new(Mutex::new(Vec::new()));
    let caller = Arc::new(BarrierWorkerCaller {
        entered_logs: entered_logs.clone(),
        release_logs: release_logs.clone(),
        logs_calls: Arc::new(AtomicUsize::new(0)),
        logs_resp: json!({"filtered": true, "logs": fake_logs}),
        restarts: restarts.clone(),
    });
    let _ = jobs.worker_caller.set(caller);

    let jobs_bg = jobs.clone();
    let listed_at = Utc::now().timestamp_millis() as f64 / 1000.0;
    let sweep = tokio::spawn(async move { run_windowed_signals_at(&jobs_bg, listed_at).await });
    entered_logs.notified().await;

    // Stop both the routed copy (7) and the non-routed proxied copy (8).
    let resp7 = ui
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/proxies/7/copies/{wid}/proxybase/stop"))
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp7.status(), StatusCode::OK);

    let resp8 = ui
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/api/proxies/8/copies/{wid}/proxybase/stop"))
                .header(header::AUTHORIZATION, format!("Bearer {admin_key}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp8.status(), StatusCode::OK);

    // Check recorded identities before releasing the sweep:
    // routed copy 7 -> instance 1; non-routed proxied copy 8 -> PROXIED_COPY_KEY + 8.
    {
        let g = jobs.fleet.inner.lock().unwrap();
        assert!(
            g.owner_stopped_at
                .contains_key(&("proxybase".to_owned(), wid, 1)),
            "routed Stop must record identity (slug, wid, 1), got keys: {:?}",
            g.owner_stopped_at.keys().collect::<Vec<_>>()
        );
        assert!(
            g.owner_stopped_at.contains_key(&(
                "proxybase".to_owned(),
                wid,
                cashpilot_server_jobs::jobs::windowed_signals::PROXIED_COPY_KEY + 8
            )),
            "non-routed proxied Stop must preserve offset identity PROXIED_COPY_KEY + pid"
        );
    }

    release_logs.notify_one();
    assert_eq!(sweep.await.unwrap(), Outcome::Success);
    assert!(
        restarts.lock().unwrap().is_empty(),
        "routed and proxied Stops must prevent auto-restart, got: {:?}",
        restarts.lock().unwrap()
    );
    assert!(
        !jobs
            .fleet
            .inner
            .lock()
            .unwrap()
            .auto_restarted_at
            .contains_key(&("proxybase".to_owned(), wid, 1)),
        "blocked routed auto-restart must not record a cooldown"
    );

    // 2. Routed Stop via proxy route must acquire shared_copy_lock(slug, wid, 1).
    let hits_before = stop_hits.load(Ordering::SeqCst);
    let guard = cashpilot_server_jobs::fleet_state::shared_copy_lock("proxybase", wid, 1)
        .lock_owned()
        .await;
    let ui_bg = ui.clone();
    let key_bg = admin_key.clone();
    let stop_task = tokio::spawn(async move {
        ui_bg
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/proxies/7/copies/{wid}/proxybase/stop"))
                    .header(header::AUTHORIZATION, format!("Bearer {key_bg}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        stop_hits.load(Ordering::SeqCst),
        hits_before,
        "routed Stop must wait for shared_copy_lock(slug, wid, 1)"
    );
    drop(guard);
    let resp_after = stop_task.await.unwrap();
    assert_eq!(resp_after.status(), StatusCode::OK);
    assert_eq!(stop_hits.load(Ordering::SeqCst), hits_before + 1);
}

#[tokio::test]
async fn windowed_signals_direct_auto_restart_requires_only_if_running_on_worker() {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::from_pairs([
        ("DATA_DIR", dir.path().to_str().unwrap()),
        ("CASHPILOT_FLEET_DIR", dir.path().to_str().unwrap()),
        ("CASHPILOT_FLEET_API_KEY", "test-fleet-key-direct-stop"),
    ]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default(),
        EndpointOverrides::new(),
    );

    let pb = jobs.catalog.get("proxybase").expect("proxybase in catalog");
    let sig = pb.data()["docker"]["health_signals"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["restart"] == json!(true)))
        .expect("proxybase restart signal");
    let pat = sig["pattern"].as_str().unwrap();
    let min_m = sig["min_matches"].as_i64().unwrap_or(1).max(1) as usize;
    let fake_logs = vec![pat.replace(".*", " ").replace("\\s+", " "); min_m + 1].join("\n");

    let seen_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let q_srv = seen_queries.clone();
    let logs_body = fake_logs.clone();
    let mock_worker = Router::new()
        .route(
            "/api/containers/proxybase/logs",
            axum::routing::get(move || {
                let body = logs_body.clone();
                async move {
                    (
                        StatusCode::OK,
                        axum::Json(json!({"filtered": true, "logs": body})),
                    )
                }
            }),
        )
        .route(
            "/api/containers/proxybase/restart",
            post(move |uri: axum::http::Uri| {
                let q = q_srv.clone();
                async move {
                    q.lock()
                        .unwrap()
                        .push(uri.query().unwrap_or_default().to_owned());
                    // Simulate a container stopped directly on the worker: 409 when only_if_running=1.
                    if uri
                        .query()
                        .is_some_and(|qs| qs.contains("only_if_running=1"))
                    {
                        (
                            StatusCode::CONFLICT,
                            axum::Json(json!({"detail": {"error": "container_not_running"}})),
                        )
                    } else {
                        (StatusCode::OK, axum::Json(json!({"status": "restarted"})))
                    }
                }
            }),
        );
    let listener = TcpListener::bind((non_loopback_local_ip(), 0))
        .await
        .unwrap();
    let worker_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, mock_worker).await.unwrap();
    });
    let worker_url = format!("http://{worker_addr}");

    let now = Utc::now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let containers = json!([
        {"slug": "proxybase", "name": "cashpilot-proxybase", "status": "running", "deployed_by": "worker", "instance": 1}
    ])
    .to_string();
    let enc_key = store.fernet().encrypt_value("worker-secret-key").unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info, api_key_enc, key_confirmed)
                 VALUES ('box-direct-stop', ?1, 'cid-direct-stop', 'online', ?2, ?3, '[]', '{\"docker_available\":true}', ?4, 1)",
                params![worker_url, hb, containers, enc_key],
            )
        })
        .unwrap();

    let shared_settings = jobs.settings.clone();
    cashpilot_server::listener::bind_worker_caller(&env, &shared_settings, store.clone(), &jobs)
        .unwrap();
    assert_eq!(
        run_windowed_signals_at(&jobs, now.timestamp() as f64).await,
        Outcome::Success
    );

    let queries = seen_queries.lock().unwrap().clone();
    assert_eq!(queries.len(), 1, "expected one restart request");
    assert!(
        queries[0].contains("only_if_running=1"),
        "WindowedSignals direct auto-restart must pass only_if_running=1 so a container stopped on the worker is not restarted, got query: {:?}",
        queries[0]
    );
    let restart_events: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM health_events WHERE slug = 'proxybase' AND event = 'restart'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        restart_events, 0,
        "409 refusal on stopped container must not record a restart health event"
    );
}
