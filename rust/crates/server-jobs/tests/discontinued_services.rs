//! End-to-end job tests for discontinued (`status: dead`) services:
//! - collection skips dead services and keeps earnings history byte-for-byte identical
//! - container-down check skips dead services and clears any existing container alert
//! - account-disabled startup restore and sweep exclude and clear dead services
//! - TrackConfiguredServices skips dead services
//! - no job stops or removes running, stopped, or remote containers of a dead service

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{
    Json, Router,
    routing::{get, post},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_notification_store::{Alert as StoreAlert, Store as NotificationStore};
use cashpilot_notifications::DeviceMasks;
use cashpilot_scheduler::{Outcome, StartupStep};
use cashpilot_scheduler_runtime::Step;
use cashpilot_server_jobs::{
    ServerJobs, WorkerCaller, WorkerJsonFuture, WorkerRestartFuture,
    jobs::{
        claims_tick::run_claims_tick,
        collect::run_collect,
        health_check::run_health_check_at,
        maintenance::run_data_retention,
        obligations::run_obligations_at,
        retry_device_links::run_retry_device_links_at,
        windowed_signals::{WorkerProxiedStartFuture, run_windowed_signals_at},
    },
    startup::{run_step, warm_collector_alerts},
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use rusqlite::params;
use serde_json::{Value, json};
use tokio::net::TcpListener;

fn open_temp_store() -> (tempfile::TempDir, ServerStore) {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    (dir, store)
}

fn make_jobs(store: ServerStore, overrides: EndpointOverrides) -> ServerJobs {
    let settings = ServerSettings::read(&Env::default()).into_result().unwrap();
    ServerJobs::new(
        store,
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        overrides,
    )
}

async fn spawn_http(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

fn snapshot_earnings_bytes(store: &ServerStore) -> Vec<u8> {
    store.with_connection(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT id, platform, balance, currency, date, source, account_id, created_at \
                 FROM earnings ORDER BY id ASC",
            )
            .unwrap();
        let rows: Vec<Value> = stmt
            .query_map([], |r| {
                Ok(json!([
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ]))
            })
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        serde_json::to_vec(&rows).unwrap()
    })
}

fn seed_worker_with_containers(
    store: &ServerStore,
    id: i64,
    name: &str,
    client_id: &str,
    seen_at: &str,
    containers: Value,
) {
    let info = json!({
        "docker_available": true,
        "containers_listed": true,
    });
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (id, name, url, status, client_id, last_heartbeat, system_info, containers) \
             VALUES (?1, ?2, ?3, 'online', ?4, ?5, ?6, ?7)",
            params![
                id,
                name,
                format!("http://127.0.0.1:{}", 18080 + id),
                client_id,
                seen_at,
                info.to_string(),
                containers.to_string(),
            ],
        )
        .unwrap();
    });
}

#[derive(Default)]
struct RecordingWorkerCaller {
    calls: Mutex<Vec<String>>,
}

impl WorkerCaller for RecordingWorkerCaller {
    fn get_json(
        &self,
        worker_id: i64,
        path: String,
        _query: Vec<(String, String)>,
        _timeout: Duration,
    ) -> WorkerJsonFuture {
        self.calls
            .lock()
            .unwrap()
            .push(format!("GET worker={worker_id} {path}"));
        Box::pin(async { Ok(json!({"filtered": true, "logs": ""})) })
    }

    fn restart_copy(
        &self,
        worker_id: i64,
        slug: String,
        instance: i64,
        _proxy_id: Option<i64>,
    ) -> WorkerRestartFuture {
        self.calls
            .lock()
            .unwrap()
            .push(format!("RESTART worker={worker_id} {slug}#{instance}"));
        Box::pin(async { Ok(()) })
    }

    fn start_proxied_copy(
        &self,
        worker_id: i64,
        slug: String,
        proxy_id: i64,
        _proxy_definition: Value,
    ) -> WorkerProxiedStartFuture {
        self.calls.lock().unwrap().push(format!(
            "START_PROXIED worker={worker_id} {slug}@p{proxy_id}"
        ));
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn collection_skips_dead_service_and_preserves_history_byte_for_byte() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("repocket", "cid-rp-1", "running")
        .unwrap();
    store
        .set_config("repocket_email", "user@example.test")
        .unwrap();
    store.set_config("repocket_password", "fixture").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id, created_at) \
             VALUES ('repocket', 1.25, 'USD', '2026-11-01', 'server', '', '2026-11-01 00:00:00'), \
                    ('repocket', 3.50, 'USD', '2026-12-01', 'server', '', '2026-12-01 00:00:00')",
            [],
        )
        .unwrap();
    });

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_auth = hits.clone();
    let hits_bal = hits.clone();
    let base = spawn_http(
        Router::new()
            .route(
                "/v1/accounts:signInWithPassword",
                post(move || {
                    let h = hits_auth.clone();
                    async move {
                        h.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"idToken": "tok-1", "refreshToken": "ref-1"}))
                    }
                }),
            )
            .route(
                "/api/reports/current",
                get(move || {
                    let h = hits_bal.clone();
                    async move {
                        h.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"centsCredited": 999}))
                    }
                }),
            ),
    )
    .await;

    let before_bytes = snapshot_earnings_bytes(&store);
    let jobs = make_jobs(
        store.clone(),
        EndpointOverrides::new()
            .with_base("repocket_firebase", &base)
            .with_base("repocket", &base),
    );
    let outcome = run_collect(&jobs, None).await;
    let after_bytes = snapshot_earnings_bytes(&store);

    assert_eq!(
        outcome,
        Outcome::Collection {
            configured: 0,
            platforms_ok: 0
        }
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "dead service provider must never be contacted"
    );
    assert_eq!(
        before_bytes, after_bytes,
        "earnings history must be byte-for-byte identical before and after collection"
    );
    assert!(
        store
            .list_alerts_by_kind("collector", 10)
            .unwrap()
            .is_empty(),
        "no collector error alert may be written for a dead service"
    );
}

#[tokio::test]
async fn container_down_check_skips_and_clears_dead_service() {
    let (_dir, store) = open_temp_store();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let seen_at = "2026-12-24 11:59:30";

    // Pre-existing container alert for repocket before it was marked dead.
    let empty_masks = DeviceMasks::from_catalog(std::iter::empty(), None);
    store
        .with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &empty_masks)?;
            ns.record_alert(
                &StoreAlert::new("container", "repocket", "Repocket stopped"),
                now - chrono::Duration::hours(2),
            )
        })
        .unwrap();

    // Worker reports repocket exited long past the container-down grace window.
    seed_worker_with_containers(
        &store,
        1,
        "box-a",
        "cid-box-a",
        seen_at,
        json!([
            {
                "slug": "repocket",
                "name": "cashpilot-repocket",
                "status": "exited",
                "finished_at": "2026-12-23T00:00:00Z",
                "deployed_by": "worker",
                "instance": 1
            }
        ]),
    );

    let jobs = make_jobs(store.clone(), EndpointOverrides::new());
    let outcome = run_health_check_at(&jobs, now).await;
    assert_eq!(outcome, Outcome::Success);

    let remaining = store.list_alerts_by_kind("container", 10).unwrap();
    assert!(
        remaining.iter().all(|a| a.subject != "repocket"),
        "dead service must not keep or raise a container-down alert: {remaining:?}"
    );
}

#[tokio::test]
async fn account_disabled_restore_and_check_exclude_and_clear_dead_service() {
    let (_dir, store) = open_temp_store();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let seen_at = "2026-12-24 11:59:30";

    // Pre-existing account_disabled alerts for dead services (iproyal and repocket).
    let empty_masks = DeviceMasks::from_catalog(std::iter::empty(), None);
    store
        .with_connection_mut(|conn| {
            let mut ns = NotificationStore::new(conn, &empty_masks)?;
            let mut a1 = StoreAlert::new("account_disabled", "iproyal", "old disabled alert");
            a1.category = Some("collector");
            ns.record_alert(&a1, now - chrono::Duration::days(1))?;
            let mut a2 = StoreAlert::new("account_disabled", "repocket", "old disabled alert");
            a2.category = Some("log");
            ns.record_alert(&a2, now - chrono::Duration::days(1))
        })
        .unwrap();

    seed_worker_with_containers(
        &store,
        1,
        "box-a",
        "cid-box-a",
        seen_at,
        json!([
            {
                "slug": "repocket",
                "name": "cashpilot-repocket",
                "status": "running",
                "fatal": "account_disabled",
                "fatal_at": "2026-12-24T11:59:00Z",
                "deployed_by": "worker",
                "instance": 1
            }
        ]),
    );

    let jobs = make_jobs(store.clone(), EndpointOverrides::new());
    warm_collector_alerts(&jobs);
    {
        let g = jobs.fleet.inner.lock().unwrap();
        assert!(!g.account_disabled.contains_key("iproyal"));
        assert!(!g.account_disabled.contains_key("repocket"));
        assert!(g.account_disabled_clear_failed.contains("iproyal"));
        assert!(g.account_disabled_clear_failed.contains("repocket"));
    }

    let outcome = run_health_check_at(&jobs, now).await;
    assert_eq!(outcome, Outcome::Success);

    {
        let g = jobs.fleet.inner.lock().unwrap();
        assert!(!g.account_disabled.contains_key("iproyal"));
        assert!(!g.account_disabled.contains_key("repocket"));
        assert!(!g.disabled_by_logs.contains_key("repocket"));
    }
    let remaining = store.list_alerts_by_kind("account_disabled", 10).unwrap();
    assert!(
        remaining.is_empty(),
        "account_disabled alerts for dead services must be cleared: {remaining:?}"
    );
}

#[tokio::test]
async fn track_configured_services_skips_dead_service() {
    let (_dir, store) = open_temp_store();
    store
        .set_config("repocket_email", "user@example.test")
        .unwrap();
    store.set_config("repocket_password", "fixture").unwrap();
    store
        .set_config("honeygain_email", "user@example.test")
        .unwrap();
    store.set_config("honeygain_password", "fixture").unwrap();

    let jobs = make_jobs(store.clone(), EndpointOverrides::new());
    run_step(&jobs, Step::Startup(StartupStep::TrackConfiguredServices))
        .await
        .unwrap();

    let deps = store.list_deployments().unwrap();
    assert!(
        deps.iter().any(|d| d.slug == "honeygain"),
        "active configured service must be tracked"
    );
    assert!(
        deps.iter().all(|d| d.slug != "repocket"),
        "dead service must never get an auto-created deployment row: {deps:?}"
    );
}

#[tokio::test]
async fn no_job_stops_or_removes_running_stopped_or_remote_dead_containers() {
    let (_dir, store) = open_temp_store();
    let now = Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
    let seen_at = "2026-12-24 11:59:30";

    // Local worker 1: one running dead container (repocket) + one stopped dead container (iproyal).
    seed_worker_with_containers(
        &store,
        1,
        "local-box",
        "cid-local",
        seen_at,
        json!([
            {
                "slug": "repocket",
                "name": "cashpilot-repocket",
                "status": "running",
                "deployed_by": "worker",
                "instance": 1
            },
            {
                "slug": "iproyal",
                "name": "cashpilot-iproyal",
                "status": "exited",
                "finished_at": "2026-12-23T00:00:00Z",
                "deployed_by": "worker",
                "instance": 1
            }
        ]),
    );
    // Remote worker 2: one running dead container (repocket).
    seed_worker_with_containers(
        &store,
        2,
        "remote-box",
        "cid-remote",
        seen_at,
        json!([
            {
                "slug": "repocket",
                "name": "cashpilot-repocket",
                "status": "running",
                "deployed_by": "worker",
                "instance": 1
            }
        ]),
    );

    store
        .save_deployment("repocket", "cid-rp-local", "running")
        .unwrap();
    store
        .save_deployment("iproyal", "cid-ip-local", "stopped")
        .unwrap();

    // The worker calls of the jobs go through `WorkerCaller`, which has no stop or remove. Both
    // workers also point at a server that records every request, so a job that calls a worker
    // by itself is seen too.
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = requests.clone();
    let worker_url = spawn_http(Router::new().fallback(
        move |method: axum::http::Method, uri: axum::http::Uri| async move {
            seen.lock()
                .unwrap()
                .push(format!("{method} {}", uri.path()));
            Json(json!({}))
        },
    ))
    .await;
    store.with_connection(|conn| {
        conn.execute("UPDATE workers SET url = ?1", params![worker_url])
            .unwrap();
    });

    let caller = Arc::new(RecordingWorkerCaller::default());
    let jobs = make_jobs(store.clone(), EndpointOverrides::new());
    let _ = jobs.worker_caller.set(caller.clone());

    // Run every background job that inspects containers, deployments, or providers.
    let _ = run_health_check_at(&jobs, now).await;
    let _ = run_collect(&jobs, None).await;
    let _ = run_windowed_signals_at(&jobs, now.timestamp() as f64).await;
    let _ = run_obligations_at(&jobs, now).await;
    let _ = run_claims_tick(&jobs).await;
    let _ = run_retry_device_links_at(&jobs, now).await;
    let _ = run_data_retention(&jobs).await;

    let calls = caller.calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|c| {
            let lower = c.to_ascii_lowercase();
            !lower.contains("stop") && !lower.contains("remove") && !lower.contains("delete")
        }),
        "no job may ever stop or remove a dead service's containers; recorded calls: {calls:?}"
    );
    let writes: Vec<String> = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| !r.starts_with("GET "))
        .cloned()
        .collect();
    assert!(
        writes.is_empty(),
        "no job may change a worker with a dead service: {writes:?}"
    );
    let deps = store.list_deployments().unwrap();
    assert!(deps.iter().any(|d| d.slug == "repocket"));
    assert!(deps.iter().any(|d| d.slug == "iproyal"));
}
