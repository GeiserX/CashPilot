//! Integration tests for first earnings collection after deploy, proxy deploy,
//! worker command deploy, and setup completion (`app/main.py:6081, 6548, 14253, 16689`).

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    routing::post,
};
use cashpilot_config::secrets::Secret;
use cashpilot_scheduler::{Clock, Config as SchedulerConfig, Job, Outcome, Restored, Run};
use cashpilot_scheduler_runtime::{Failed, Jobs, Stamp, Stamps, Step, driver_with_steps};
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;

struct GatedCollector {
    started: Arc<AtomicUsize>,
    in_flight: Arc<AtomicUsize>,
    max_concurrent: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    hold: Arc<std::sync::atomic::AtomicBool>,
}

impl Jobs for GatedCollector {
    async fn step(&self, _step: Step) -> Result<(), Failed> {
        Ok(())
    }

    async fn run(&self, run: Run) -> Outcome {
        if run.job == Job::Collect {
            self.started.fetch_add(1, Ordering::SeqCst);
            let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(cur, Ordering::SeqCst);
            self.entered.notify_waiters();
            if self.hold.load(Ordering::SeqCst) {
                self.release.notified().await;
            }
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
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

fn local_ip() -> std::net::IpAddr {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    sock.connect("10.255.255.255:1").unwrap();
    sock.local_addr().unwrap().ip()
}

async fn start_mock_worker() -> String {
    let app =
        Router::new()
            .route(
                "/api/containers/{slug}/deploy",
                post(|| async {
                    Json(json!({
                        "status": "deployed",
                        "container_id": "mock-cid-1"
                    }))
                }),
            )
            .route(
                "/api/containers/{slug}/deploy-checked",
                axum::routing::get(|| async { Json(json!({"exists": false, "target": "none"})) })
                    .post(|| async {
                        Json(json!({
                            "status": "deployed",
                            "container_id": "mock-cid-1"
                        }))
                    }),
            )
            .route(
                "/api/proxied/{slug}/{proxy_id}/deploy",
                axum::routing::get(|| async { Json(json!({"exists": false, "target": "none"})) })
                    .post(|| async {
                        Json(json!({
                            "status": "deployed",
                            "container_id": "mock-proxied-cid-1",
                            "exit": {"ip": "203.0.113.10", "country": "ES"}
                        }))
                    }),
            );
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn wait_for_starts(counter: &AtomicUsize, want: usize) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while counter.load(Ordering::SeqCst) < want {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for collection starts >= {want}, got {}",
            counter.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn send_json(
    app: &Router,
    method: &str,
    uri: &str,
    session_cookie: &str,
    body: Value,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8080")
        .header(header::ORIGIN, "http://127.0.0.1:8080")
        .header(
            header::COOKIE,
            format!("cashpilot_session={session_cookie}"),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn deploy_routed_deploy_worker_command_and_setup_trigger_collection_nonblocking_and_serialized()
 {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..OpenOptions::default()
        },
    )
    .unwrap();
    let store = Arc::new(store);
    let worker_url = start_mock_worker().await;
    let admin_key = "fixture-admin-key-collection-triggers";

    let proxy_def = store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "proxy-1",
                "kind": "http",
                "host": "127.0.0.1",
                "port": 3128
            })
            .to_string(),
        )
        .unwrap();

    // A worker takes commands only with its own confirmed key.
    let worker_key_enc = store
        .fernet()
        .encrypt_value("fixture-worker-key-collection-triggers")
        .unwrap();

    // Seed an owner, an online worker pointing at our mock worker, and a proxy.
    let worker_id: i64 = store
        .with_connection_mut(|conn| -> rusqlite::Result<i64> {
            conn.execute(
                "INSERT INTO users (id, username, password, role) VALUES (1, 'alice', 'x', 'owner')",
                [],
            )?;
            conn.execute(
                "INSERT INTO workers (name, url, client_id, status, last_heartbeat, system_info, containers, api_key_enc, key_confirmed) \
                 VALUES ('box-a', ?1, 'box-a-cid', 'online', '2026-12-25T10:00:00Z', '{\"docker_available\":true,\"features\":[\"route_at_deploy\",\"proxied_isolation\",\"proxy_tunnel\",\"proxied_copies\",\"proxy_http\"]}', '[]', ?2, 1)",
                [&worker_url, &worker_key_enc],
            )?;
            let wid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO proxies (id, definition_encrypted, state, created_at) VALUES (1, ?1, '{}', '2026-12-25T10:00:00Z')",
                [&proxy_def],
            )?;
            Ok(wid)
        })
        .unwrap();

    let started = Arc::new(AtomicUsize::new(0));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let collector = GatedCollector {
        started: Arc::clone(&started),
        in_flight: Arc::clone(&in_flight),
        max_concurrent: Arc::clone(&max_concurrent),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        hold: Arc::clone(&hold),
    };

    let sched_cfg = SchedulerConfig {
        collection_interval_minutes: NonZeroU32::new(60).unwrap(),
        collection_timeout: Some(Duration::from_secs(30)),
        updates_enabled: false,
        enabled_jobs: Some(&[Job::Collect]),
    };
    let (handle, owner) = driver_with_steps(sched_cfg, &[], collector, FakeStamps, || Clock {
        wall: Duration::from_secs(1_700_000_000),
        monotonic: Duration::from_secs(10),
    });
    let owner_task = tokio::spawn(owner);
    assert!(handle.snapshot().await.is_ok());

    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("fixture-secret-key-collection-triggers"),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(admin_key)),
            fleet: Some(Secret::new("fixture-fleet-key-triggers")),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: Some(handle.clone()),
        rates: None,
        fixed_now: None,
    })
    .unwrap();
    let session_cookie =
        routers
            .auth
            .sessions
            .create_token(1, "alice", cashpilot_server_auth::Role::Owner);
    let app = routers.ui;

    // Wait for any startup collection (if enabled) to settle, then record baseline.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let base = started.load(Ordering::SeqCst);

    // 1. POST /api/preferences with setup_completed: false does NOT trigger collection.
    let (st, body1) = send_json(
        &app,
        "POST",
        "/api/preferences",
        &session_cookie,
        json!({"setup_completed": false}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "prefs false body: {body1}");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(started.load(Ordering::SeqCst), base);

    // 2. POST /api/preferences with setup_completed: true triggers collection WITHOUT blocking response.
    hold.store(true, Ordering::SeqCst);
    let (st, body2) = tokio::time::timeout(
        Duration::from_secs(2),
        send_json(
            &app,
            "POST",
            "/api/preferences",
            &session_cookie,
            json!({"setup_completed": true}),
        ),
    )
    .await
    .expect("setup response must not wait for blocked collector");
    assert_eq!(st, StatusCode::OK, "prefs true body: {body2}");
    wait_for_starts(&started, base + 1).await;

    // While collector is held in flight, a second trigger must NOT start a second concurrent collection.
    let (st2, _) = tokio::time::timeout(
        Duration::from_secs(2),
        send_json(
            &app,
            "POST",
            "/api/preferences",
            &session_cookie,
            json!({"setup_completed": true}),
        ),
    )
    .await
    .expect("second setup response must not block");
    assert_eq!(st2, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        started.load(Ordering::SeqCst),
        base + 1,
        "overlapping trigger must not start a second collection"
    );
    assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);

    // Release the held collector and turn off hold.
    hold.store(false, Ordering::SeqCst);
    release.notify_waiters();
    while in_flight.load(Ordering::SeqCst) > 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 3. Direct deploy (`POST /api/deploy/honeygain`) triggers collection.
    let before_direct = started.load(Ordering::SeqCst);
    let (st3, body3) = send_json(
        &app,
        "POST",
        "/api/deploy/honeygain",
        &session_cookie,
        json!({
            "worker_id": worker_id,
            "env": {"HONEYGAIN_EMAIL": "fixture@example.com", "HONEYGAIN_PASSWORD": "fixture-password"}
        }),
    )
    .await;
    assert_eq!(st3, StatusCode::OK, "direct deploy body: {body3}");
    wait_for_starts(&started, before_direct + 1).await;

    // 4. Worker command deploy (`POST /api/workers/{id}/command`) triggers collection.
    let before_cmd = started.load(Ordering::SeqCst);
    let (st4, body4) = send_json(
        &app,
        "POST",
        &format!("/api/workers/{worker_id}/command"),
        &session_cookie,
        json!({
            "command": "deploy",
            "slug": "honeygain",
            "spec": {
                "image": "honeygain/honeygain:latest",
                "container_name": "cashpilot-honeygain",
                "env": {"HONEYGAIN_EMAIL": "fixture@example.com"}
            }
        }),
    )
    .await;
    assert_eq!(st4, StatusCode::OK, "worker command deploy body: {body4}");
    wait_for_starts(&started, before_cmd + 1).await;

    // 5. Routed/proxy deploy (`POST /api/deploy/honeygain` with `route: 1` on a second worker) triggers collection.
    let worker_id_2: i64 = store
        .with_connection_mut(|conn| -> rusqlite::Result<i64> {
            conn.execute(
                "INSERT INTO workers (name, url, client_id, status, last_heartbeat, system_info, containers, api_key_enc, key_confirmed) \
                 VALUES ('box-b', ?1, 'box-b-cid', 'online', '2026-12-25T10:00:00Z', '{\"docker_available\":true,\"features\":[\"route_at_deploy\",\"proxied_isolation\",\"proxy_tunnel\",\"proxied_copies\",\"proxy_http\"]}', '[]', ?2, 1)",
                [&worker_url, &worker_key_enc],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();
    let before_routed = started.load(Ordering::SeqCst);
    let (st5, body5) = send_json(
        &app,
        "POST",
        &format!("/api/deploy/honeygain?worker_id={worker_id_2}"),
        &session_cookie,
        json!({
            "route": 1,
            "route_acknowledged": ["account_risk"],
            "env": {"HONEYGAIN_EMAIL": "fixture@example.com", "HONEYGAIN_PASSWORD": "fixture-password"}
        }),
    )
    .await;
    assert_eq!(st5, StatusCode::OK, "routed deploy body: {body5}");
    wait_for_starts(&started, before_routed + 1).await;

    assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
    handle.shutdown();
    let _ = owner_task.await;
}
