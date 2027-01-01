//! Comprehensive parity & resilience tests for:
//! - Startup steps: `LoadNotificationPreferences`, `WarmCollectorAlerts`, `CheckNotificationChannels`
//! - Jobs: `StaleWorkers`, `HealthCheck`, `RetryDeviceLinks`, `WindowedSignals`
//! - Production paths: real TLS HTTP client, hanging server timeout, disconnect/shutdown
//!   without half-written rows, restart mid-outage dedupe, recovery & re-arm, user's language.

use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::{BEFORE_START, Config as SchedulerConfig, Job, Outcome, StartupStep};
use cashpilot_scheduler_runtime::{Jobs, Step, driver_with_steps, system_clock};
use cashpilot_server_jobs::{
    IMPLEMENTED_JOBS, IMPLEMENTED_STARTUP_STEPS, NotifyConfig, ServerJobs, ServerStoreStamps,
    WorkerCaller, WorkerJsonFuture, WorkerRestartFuture,
    jobs::{
        exchange_rates,
        health_check::run_health_check_at,
        retry_device_links::{copy_device_id, run_retry_device_links_at},
        stale_workers::run_stale_workers_at,
        windowed_signals::{probe_fingerprint, run_windowed_signals_at},
    },
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rusqlite::params;
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

struct TlsCaptureServer {
    base_url: String,
    ca_pem: Vec<u8>,
    captured: Arc<Mutex<Vec<(String, String, Value)>>>,
    hits: Arc<AtomicUsize>,
}

#[allow(deprecated)]
async fn spawn_tls_server(
    handler: impl Fn(String, Value) -> (StatusCode, Value) + Send + Sync + 'static,
    hang: bool,
) -> TlsCaptureServer {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let ca_pem = cert.cert.pem().into_bytes();
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));

    let tls_cfg =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let hits = Arc::new(AtomicUsize::new(0));
    let handler = Arc::new(handler);

    let cap_clone = captured.clone();
    let hits_clone = hits.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let captured = cap_clone.clone();
            let hits = hits_clone.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let io = TokioIo::new(tls);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let captured = captured.clone();
                    let hits = hits.clone();
                    let handler = handler.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if hang {
                            tokio::time::sleep(Duration::from_secs(60)).await;
                        }
                        let path = req.uri().path().to_owned();
                        let title = req
                            .headers()
                            .get("title")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        use http_body_util::BodyExt;
                        let body_bytes = req
                            .into_body()
                            .collect()
                            .await
                            .map(|c| c.to_bytes())
                            .unwrap_or_default();
                        let body_val =
                            serde_json::from_slice::<Value>(&body_bytes).unwrap_or_else(|_| {
                                Value::String(String::from_utf8_lossy(&body_bytes).into_owned())
                            });
                        captured
                            .lock()
                            .unwrap()
                            .push((path.clone(), title, body_val.clone()));
                        let (status, resp_val) = handler(path, body_val);
                        let resp_body = serde_json::to_vec(&resp_val).unwrap_or_default();
                        Ok::<_, hyper::Error>(
                            Response::builder()
                                .status(status)
                                .header("content-type", "application/json")
                                .body(http_body_util::Full::new(bytes::Bytes::from(resp_body)))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    TlsCaptureServer {
        base_url: format!("https://localhost:{port}"),
        ca_pem,
        captured,
        hits,
    }
}

fn open_test_jobs(
    dir: &std::path::Path,
    client: HttpClient,
    overrides: EndpointOverrides,
    notify: NotifyConfig,
) -> (ServerStore, ServerJobs) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let jobs = ServerJobs::new(store.clone(), settings, client, overrides).with_notify(notify);
    (store, jobs)
}

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 23, 12, 0, 0).unwrap()
}

#[allow(clippy::too_many_arguments)]
fn insert_worker(
    store: &ServerStore,
    client_id: &str,
    name: &str,
    status: &str,
    last_heartbeat: &str,
    containers: &str,
    system_info: &str,
    api_key_enc: Option<&str>,
) -> i64 {
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, containers, apps, system_info, last_heartbeat, api_key_enc)
                 VALUES (?1, ?2, 'http://192.168.1.50:8081', ?3, ?4, '[]', ?5, ?6, ?7)",
                params![client_id, name, status, containers, system_info, last_heartbeat, api_key_enc],
            )?;
            Ok::<_, rusqlite::Error>(c.last_insert_rowid())
        })
        .unwrap()
}

#[tokio::test]
async fn stale_workers_tls_localized_restart_dedupe_and_sustained_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let tls = spawn_tls_server(|_, _| (StatusCode::OK, json!({"ok": true})), false).await;
    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &tls.ca_pem).unwrap();
    let notify = NotifyConfig::default().with_webhook(format!("{}/hook", tls.base_url));
    let (store, jobs) = open_test_jobs(
        dir.path(),
        client.clone(),
        EndpointOverrides::new(),
        notify.clone(),
    );

    // Set owner's background locale to Spanish and restore it via startup steps.
    store.set_config("_background_locale", "es").unwrap();
    assert!(
        jobs.step(Step::Startup(StartupStep::RestoreLocale))
            .await
            .is_ok()
    );
    assert!(
        jobs.step(Step::Startup(StartupStep::LoadNotificationPreferences))
            .await
            .is_ok()
    );
    assert!(
        jobs.step(Step::Startup(StartupStep::WarmCollectorAlerts))
            .await
            .is_ok()
    );
    assert!(
        jobs.step(Step::Startup(StartupStep::CheckNotificationChannels))
            .await
            .is_ok()
    );

    let now = fixed_now();
    let stale_hb = (now - ChronoDuration::seconds(240))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let android_recent_hb = (now - ChronoDuration::seconds(600))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let old_unenrolled_hb = (now - ChronoDuration::seconds(4000))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    let enc_key = store.fernet().encrypt_value("worker-secret").unwrap();

    // 1. Stale Docker worker (enrolled)
    let w_docker = insert_worker(
        &store,
        "cid-docker-1",
        "box-alpha",
        "online",
        &stale_hb,
        "[]",
        r#"{"docker_available":true}"#,
        Some(&enc_key),
    );
    // 2. Android worker silent for 10 min (< 45 min threshold -> stays online!)
    let w_phone = insert_worker(
        &store,
        "cid-phone-1",
        "pixel-7",
        "online",
        &android_recent_hb,
        "[]",
        r#"{"device_type":"android"}"#,
        Some(&enc_key),
    );
    // 3. Offline unenrolled worker > 1h -> purged; offline enrolled worker > 1h -> kept!
    let w_unenrolled = insert_worker(
        &store,
        "cid-unenrolled",
        "temp-box",
        "offline",
        &old_unenrolled_hb,
        "[]",
        "{}",
        None,
    );
    let w_enrolled_old = insert_worker(
        &store,
        "cid-enrolled-old",
        "keeper-box",
        "offline",
        &old_unenrolled_hb,
        "[]",
        "{}",
        Some(&enc_key),
    );

    let t0 = Instant::now();
    assert_eq!(run_stale_workers_at(&jobs, now, t0).await, Outcome::Success);
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;

    // Docker worker marked offline, phone stayed online, unenrolled purged, enrolled kept.
    let workers = store.list_workers_full().unwrap();
    assert_eq!(
        workers.iter().find(|w| w.id == w_docker).unwrap().status,
        "offline"
    );
    assert_eq!(
        workers.iter().find(|w| w.id == w_phone).unwrap().status,
        "online"
    );
    assert!(workers.iter().all(|w| w.id != w_unenrolled));
    assert!(workers.iter().any(|w| w.id == w_enrolled_old));

    // Real TLS webhook received localized Spanish alert for box-alpha (and keeper-box).
    let pushes = tls.captured.lock().unwrap().clone();
    assert!(
        pushes.iter().any(|(_, _, body)| {
            body["subject"] == "cid-docker-1"
                && body["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("box-alpha") && !m.contains("has not sent"))
        }),
        "expected Spanish localized offline alert over TLS, got: {pushes:?}"
    );
    let hits_before_restart = tls.hits.load(Ordering::SeqCst);

    // Simulate server restart in the middle of the outage: drop old store/jobs and reopen on same DB.
    drop(jobs);
    drop(store);
    let (store, jobs_after_restart) =
        open_test_jobs(dir.path(), client, EndpointOverrides::new(), notify);
    assert!(
        jobs_after_restart
            .step(Step::Startup(StartupStep::RestoreLocale))
            .await
            .is_ok()
    );
    assert!(
        jobs_after_restart
            .step(Step::Startup(StartupStep::WarmCollectorAlerts))
            .await
            .is_ok()
    );
    // Re-running stale_workers after restart must NOT re-push inside cooldown!
    assert_eq!(
        run_stale_workers_at(&jobs_after_restart, now + ChronoDuration::minutes(2), t0).await,
        Outcome::Success
    );
    assert_eq!(
        tls.hits.load(Ordering::SeqCst),
        hits_before_restart,
        "restart mid-outage must not double-push"
    );

    // Worker comes back online: requires 2 consecutive sweeps to clear alert (app/main.py:3147).
    let fresh_hb = (now + ChronoDuration::minutes(4))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET status = 'online', last_heartbeat = ?1 WHERE id = ?2",
                params![fresh_hb, w_docker],
            )
        })
        .unwrap();

    // 1st online sweep must NOT clear alert yet.
    let t1 = now + ChronoDuration::minutes(6);
    let hb1 = t1.format("%Y-%m-%d %H:%M:%S").to_string();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET last_heartbeat = ?1 WHERE id = ?2",
                params![hb1, w_docker],
            )
        })
        .unwrap();
    assert_eq!(
        run_stale_workers_at(&jobs_after_restart, t1, t0).await,
        Outcome::Success
    );
    let alerts = store.list_alerts_by_kind("worker", 20).unwrap();
    assert!(
        alerts.iter().any(|a| a.subject == "cid-docker-1"),
        "1st online sweep must NOT clear alert yet"
    );

    // 2nd consecutive online sweep clears the alert!
    let t2 = now + ChronoDuration::minutes(8);
    let hb2 = t2.format("%Y-%m-%d %H:%M:%S").to_string();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET last_heartbeat = ?1 WHERE id = ?2",
                params![hb2, w_docker],
            )
        })
        .unwrap();
    assert_eq!(
        run_stale_workers_at(&jobs_after_restart, t2, t0).await,
        Outcome::Success
    );
    let alerts = store.list_alerts_by_kind("worker", 20).unwrap();
    assert!(
        alerts.iter().all(|a| a.subject != "cid-docker-1"),
        "2nd consecutive online sweep must clear worker alert"
    );
}

#[tokio::test]
async fn hanging_notify_server_times_out_and_releases_alert_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    // Real TLS server that accepts the connection and hangs for 60 s without responding.
    let tls = spawn_tls_server(|_, _| (StatusCode::OK, json!({})), true).await;
    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(4), &tls.ca_pem).unwrap();
    let notify = NotifyConfig::default()
        .with_webhook(format!("{}/hook", tls.base_url))
        .with_timeout(Duration::from_secs(4));
    let (store, jobs) = open_test_jobs(dir.path(), client, EndpointOverrides::new(), notify);

    let now = fixed_now();
    let stale_hb = (now - ChronoDuration::seconds(300))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    insert_worker(
        &store,
        "cid-retry",
        "retry-box",
        "online",
        &stale_hb,
        "[]",
        r#"{"docker_available":true}"#,
        Some("enc:k"),
    );

    let started = Instant::now();
    assert_eq!(
        run_stale_workers_at(&jobs, now, Instant::now()).await,
        Outcome::Success
    );
    // Background push must not block the sweep itself (returns well before the 4s push timeout).
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "sweep must not block waiting on hanging push channel, took {:?}",
        started.elapsed()
    );
    jobs.fleet.drain_pushes(Duration::from_secs(10)).await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "hanging TLS server must be bounded by timeout"
    );
    assert_eq!(
        tls.hits.load(Ordering::SeqCst),
        1,
        "request must have reached the hanging TLS server"
    );
    // Because all configured targets timed out, the worker row stays in the bell with
    // `push_pending = true` so the next cycle retries delivery.
    let alerts = store.list_alerts_by_kind("worker", 10).unwrap();
    assert_eq!(
        alerts.len(),
        1,
        "failed delivery must retain worker alert in bell, got: {alerts:?}"
    );
    assert!(
        alerts[0].push_pending,
        "failed delivery must keep push_pending=true for retry, got: {alerts:?}"
    );
}

#[tokio::test]
async fn health_check_events_container_down_account_disabled_missing_proxied_stall_and_docker() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_test_jobs(
        dir.path(),
        HttpClient::default(),
        EndpointOverrides::new(),
        NotifyConfig::default(),
    );
    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let down_since = (now - ChronoDuration::minutes(35)).to_rfc3339();
    let deployed_long_ago = (now - ChronoDuration::hours(2))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    // Online Docker worker reporting:
    // - earnapp: running (check_ok)
    // - honeygain: exited 35 min ago (> 30 min grace) with exit_code 1 (container alert!)
    // - traffmonetizer: exited 35 min ago but stopped by CashPilotClub (NO container alert!)
    // - pawns: fatal=account_disabled (account_disabled alert, suppresses container alert!)
    let containers = json!([
        {"slug": "earnapp", "name": "cashpilot-earnapp", "status": "running", "deployed_by": "worker", "instance": 1},
        {"slug": "honeygain", "name": "cashpilot-honeygain", "status": "exited", "deployed_by": "worker", "instance": 1, "finished_at": down_since, "exit_code": 1, "restart_policy": "no"},
        {"slug": "traffmonetizer", "name": "cashpilot-traffmonetizer", "status": "exited", "deployed_by": "worker", "instance": 1, "finished_at": down_since},
        {"slug": "pawns", "name": "cashpilot-pawns", "status": "exited", "deployed_by": "worker", "instance": 1, "finished_at": down_since, "fatal": "account_disabled", "fatal_at": down_since}
    ])
    .to_string();
    let sys_info = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "routes_read": true,
        "features": ["proxy_tunnel"],
        "proxied": []
    })
    .to_string();
    let wid = insert_worker(
        &store,
        "cid-hc-1",
        "hc-box",
        "online",
        &hb,
        &containers,
        &sys_info,
        Some("enc:k"),
    );

    // Record owner Stop for traffmonetizer on wid copy 1.
    store
        .record_health_event("traffmonetizer", "stop", "", Some(wid), Some(1))
        .unwrap();

    // Missing deployment: packetstream deployed 2 hours ago, absent from heartbeat!
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, deployed_at, status) VALUES ('packetstream', 'abc', ?1, 'running')",
                [&deployed_long_ago],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('packetstream', ?1, '', ?2)",
                params![wid, &deployed_long_ago],
            )
        })
        .unwrap();

    // Run 1: seeds first_missing for packetstream; raises container (honeygain) and account_disabled (pawns).
    assert_eq!(run_health_check_at(&jobs, now).await, Outcome::Success);

    let events: Vec<(String, String, String)> = store
        .with_connection(|c| {
            let mut st = c.prepare("SELECT slug, event, detail FROM health_events WHERE event IN ('check_ok','check_down')")?;
            let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap();
    assert!(events.contains(&("earnapp".into(), "check_ok".into(), String::new())));
    assert!(events.contains(&("honeygain".into(), "check_down".into(), "exited".into())));
    assert!(events.contains(&(
        "packetstream".into(),
        "check_down".into(),
        "missing from heartbeat".into()
    )));

    let container_alerts = store.list_alerts_by_kind("container", 10).unwrap();
    assert_eq!(container_alerts.len(), 1);
    assert_eq!(container_alerts[0].subject, "honeygain");

    let disabled_alerts = store.list_alerts_by_kind("account_disabled", 10).unwrap();
    assert_eq!(disabled_alerts.len(), 1);
    assert_eq!(disabled_alerts[0].subject, "pawns");

    // Run 2 at +35 min: packetstream now past MISSING_GRACE (30 min) -> missing alert!
    let t_later = now + ChronoDuration::minutes(35);
    assert_eq!(run_health_check_at(&jobs, t_later).await, Outcome::Success);
    let missing_alerts = store.list_alerts_by_kind("missing", 10).unwrap();
    assert_eq!(missing_alerts.len(), 1);
    assert_eq!(missing_alerts[0].subject, "packetstream");

    // Worker loses Docker for 1900 seconds (> 30 min grace) -> docker alert!
    let blind_info = json!({
        "docker_available": false,
        "docker_unreachable_for": 1900,
        "docker_access": "proxy"
    })
    .to_string();
    let hb_later = t_later.format("%Y-%m-%d %H:%M:%S").to_string();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET system_info = ?1, last_heartbeat = ?2 WHERE id = ?3",
                params![blind_info, hb_later, wid],
            )
        })
        .unwrap();
    assert_eq!(run_health_check_at(&jobs, t_later).await, Outcome::Success);
    let docker_alerts = store.list_alerts_by_kind("docker", 10).unwrap();
    assert_eq!(docker_alerts.len(), 1);
    assert_eq!(docker_alerts[0].subject, "cid-hc-1");

    // Docker recovers -> docker alert clears!
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET system_info = ?1 WHERE id = ?2",
                params![sys_info, wid],
            )
        })
        .unwrap();
    assert_eq!(run_health_check_at(&jobs, t_later).await, Outcome::Success);
    assert!(store.list_alerts_by_kind("docker", 10).unwrap().is_empty());
}

#[tokio::test]
async fn retry_device_links_tls_success_backoff_and_masked_give_up() {
    let dir = tempfile::tempdir().unwrap();
    let mode = Arc::new(Mutex::new("retry"));
    let mode_clone = mode.clone();
    let tls = spawn_tls_server(
        move |path, _body| {
            let m = *mode_clone.lock().unwrap();
            if path.ends_with("/api/device/add") {
                match m {
                    "ok" => (StatusCode::OK, json!({"status": "success"})),
                    _ => (
                        StatusCode::BAD_REQUEST,
                        json!({"details": "Device not seen yet, please try again"}),
                    ),
                }
            } else {
                (StatusCode::OK, json!({"status": "not_found"}))
            }
        },
        false,
    )
    .await;

    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &tls.ca_pem).unwrap();
    let overrides = EndpointOverrides::new().with_base("proxyrack", &tls.base_url);
    let (store, jobs) = open_test_jobs(dir.path(), client, overrides, NotifyConfig::default());

    store
        .set_config("proxyrack_api_key", "secret-pr-key")
        .unwrap();
    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let wid = insert_worker(
        &store,
        "cid-pr",
        "pr-box",
        "online",
        &hb,
        "[]",
        "{}",
        Some("enc:k"),
    );

    let orig_uuid = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    let derived_uuid = copy_device_id(orig_uuid, 7).unwrap();
    assert_eq!(derived_uuid.len(), orig_uuid.len());
    assert_ne!(derived_uuid, orig_uuid);

    // Save deployment_spec with UUID and a proxied_copies row for proxy 7.
    let spec_enc = store
        .fernet()
        .encrypt_value(&json!({"env": {"UUID": orig_uuid}}).to_string())
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('proxyrack', ?1, ?2)",
                params![wid, spec_enc],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (7, ?1, 'proxyrack')",
                [wid],
            )
        })
        .unwrap();

    // 1. Due pending link for derived proxied UUID: RetryLater -> attempts=1, backoff=12 min.
    let due_time = (now - ChronoDuration::minutes(1))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, attempts, first_at, next_at, gave_up)
                 VALUES ('proxyrack', ?1, 'box-p7', 0, ?2, ?2, 0)",
                params![derived_uuid, due_time],
            )
        })
        .unwrap();

    assert_eq!(
        run_retry_device_links_at(&jobs, now).await,
        Outcome::Success
    );
    let row =
        store
            .with_connection(|c| {
                c.query_row(
                "SELECT attempts, gave_up, next_at FROM pending_device_links WHERE device_id = ?1",
                [&derived_uuid],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
            )
            })
            .unwrap();
    assert_eq!(row.0, 1);
    assert_eq!(row.1, 0);
    assert_eq!(
        row.2,
        (now + ChronoDuration::minutes(12))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    );

    // 2. Provider now succeeds -> row deleted and `device_linked` health event recorded!
    *mode.lock().unwrap() = "ok";
    assert_eq!(
        run_retry_device_links_at(&jobs, now + ChronoDuration::minutes(15)).await,
        Outcome::Success
    );
    assert!(
        store
            .list_due_device_links("2099-01-01 00:00:00")
            .unwrap()
            .is_empty()
    );
    let linked_count: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM health_events WHERE slug = 'proxyrack' AND event = 'device_linked'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(linked_count, 1);

    // 3. Past 24h give-up -> gave_up=1 and masked `notice` alert (never contains full UUID!).
    *mode.lock().unwrap() = "retry";
    let old_first = (now - ChronoDuration::hours(25))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, attempts, first_at, next_at, gave_up)
                 VALUES ('proxyrack', ?1, 'box-main', 5, ?2, ?3, 0)",
                params![orig_uuid, old_first, due_time],
            )
        })
        .unwrap();
    assert_eq!(
        run_retry_device_links_at(&jobs, now).await,
        Outcome::Success
    );
    let notice = store.list_alerts_by_kind("notice", 5).unwrap();
    assert_eq!(notice.len(), 1);
    assert!(
        !notice[0].message.contains(orig_uuid),
        "full device id must never appear in alert message: {}",
        notice[0].message
    );
    assert!(
        notice[0].message.contains("...6789"),
        "masked suffix must appear in notice: {}",
        notice[0].message
    );
}

type RestartRecord = (i64, String, i64, Option<i64>);

struct MockWorkerCaller {
    logs_resp: Mutex<Value>,
    probes_resp: Mutex<Value>,
    restarts: Mutex<Vec<RestartRecord>>,
    refuse_restart: std::sync::atomic::AtomicBool,
}

impl WorkerCaller for MockWorkerCaller {
    fn get_json(
        &self,
        _worker_id: i64,
        path: String,
        _query: Vec<(String, String)>,
        _timeout: Duration,
    ) -> WorkerJsonFuture {
        let val = if path == "/api/health-probes" {
            self.probes_resp.lock().unwrap().clone()
        } else {
            self.logs_resp.lock().unwrap().clone()
        };
        Box::pin(async move { Ok(val) })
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
        let refuse = self.refuse_restart.load(Ordering::SeqCst);
        Box::pin(async move { if refuse { Err(409) } else { Ok(()) } })
    }
}

#[tokio::test]
async fn windowed_signals_probes_hints_and_auto_restart_respect_owner_stop() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_test_jobs(
        dir.path(),
        HttpClient::default(),
        EndpointOverrides::new(),
        NotifyConfig::default(),
    );

    // Find a catalog service with `health_probe` (mysterium) to verify fingerprint & probe hits.
    let myst = jobs.catalog.get("mysterium").expect("mysterium in catalog");
    let probe_spec = &myst.data()["docker"]["health_probe"];
    let fp = probe_fingerprint(probe_spec);
    assert_eq!(fp.len(), 16);

    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let containers = json!([
        {"slug": "mysterium", "name": "cashpilot-mysterium", "status": "running", "deployed_by": "worker", "instance": 1}
    ])
    .to_string();
    let wid = insert_worker(
        &store,
        "cid-win",
        "win-box",
        "online",
        &hb,
        &containers,
        r#"{"docker_available":true}"#,
        Some("enc:k"),
    );

    let mock = Arc::new(MockWorkerCaller {
        logs_resp: Mutex::new(json!({"filtered": true, "logs": ""})),
        probes_resp: Mutex::new(json!({
            "probes": [
                {"slug": "mysterium", "instance": 1, "definition": fp, "hits": [0], "unread": []}
            ]
        })),
        restarts: Mutex::new(Vec::new()),
        refuse_restart: std::sync::atomic::AtomicBool::new(false),
    });
    let _ = jobs.worker_caller.set(mock.clone());

    let t0 = now.timestamp() as f64;
    assert_eq!(run_windowed_signals_at(&jobs, t0).await, Outcome::Success);
    let hints = jobs.fleet.windowed_hints_for("mysterium", wid, 1);
    assert!(
        !hints.is_empty(),
        "expected mysterium probe hit to populate windowed_hints"
    );
    assert!(
        hints[0].contains("192.168.1.50") || !hints[0].contains("${HOST_ADDRESS}"),
        "expected HOST_ADDRESS interpolated: {:?}",
        hints
    );

    // Test auto-restart on a catalog service with `restart: true` (proxybase) + 6h cooldown + owner stop.
    let pb = jobs
        .catalog
        .get("proxybase")
        .expect("catalog must contain proxybase");
    let sig = pb.data()["docker"]["health_signals"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["restart"] == json!(true)))
        .expect("proxybase must declare a restart: true health signal");
    let pat = sig["pattern"]
        .as_str()
        .expect("restart signal must declare a pattern");
    let c_pb = json!([
        {"slug": "proxybase", "name": "cashpilot-proxybase", "status": "running", "deployed_by": "worker", "instance": 1}
    ])
    .to_string();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET containers = ?1 WHERE id = ?2",
                params![c_pb, wid],
            )
        })
        .unwrap();
    let min_m = sig["min_matches"].as_i64().unwrap_or(1).max(1) as usize;
    let sample_line = pat.replace(".*", " ").replace("\\s+", " ");
    let fake_logs = vec![sample_line; min_m + 1].join("\n");
    *mock.logs_resp.lock().unwrap() = json!({"filtered": true, "logs": fake_logs});

    // A worker that refuses (409, nothing restarted) must not use up the cooldown.
    mock.refuse_restart.store(true, Ordering::SeqCst);
    assert_eq!(run_windowed_signals_at(&jobs, t0).await, Outcome::Success);
    assert_eq!(mock.restarts.lock().unwrap().len(), 1);
    mock.refuse_restart.store(false, Ordering::SeqCst);
    mock.restarts.lock().unwrap().clear();

    // First sweep: triggers auto-restart and records `restart` health event.
    assert_eq!(run_windowed_signals_at(&jobs, t0).await, Outcome::Success);
    assert_eq!(mock.restarts.lock().unwrap().len(), 1);

    // Second sweep 1 hour later: suppressed by 6h cooldown.
    assert_eq!(
        run_windowed_signals_at(&jobs, t0 + 3600.0).await,
        Outcome::Success
    );
    assert_eq!(mock.restarts.lock().unwrap().len(), 1);

    // Owner stops the copy at t0 + 7h: sweep at t0 + 7h must NOT restart it.
    let t_after = t0 + 7.0 * 3600.0;
    jobs.fleet.record_owner_stop("proxybase", wid, 1, t_after);
    assert_eq!(
        run_windowed_signals_at(&jobs, t_after).await,
        Outcome::Success
    );
    assert_eq!(mock.restarts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn scheduler_schedule_order_isolation_and_bounded_shutdown() {
    // Verify IMPLEMENTED_STARTUP_STEPS is a strict subsequence of BEFORE_START.
    let mut prev_idx = 0usize;
    for step in IMPLEMENTED_STARTUP_STEPS {
        let idx = BEFORE_START
            .iter()
            .position(|s| s == step)
            .expect("step must exist in BEFORE_START");
        assert!(
            idx >= prev_idx,
            "startup step {step:?} out of BEFORE_START order"
        );
        prev_idx = idx + 1;
    }

    // Verify intervals and first-run delays match 3.x.
    let specs: BTreeMap<Job, (Duration, Duration)> = SchedulerConfig::default()
        .jobs()
        .into_iter()
        .map(|s| (s.job, (s.interval, s.first)))
        .collect();
    assert_eq!(
        specs[&Job::StaleWorkers],
        (Duration::from_secs(120), Duration::from_secs(120))
    );
    assert_eq!(
        specs[&Job::RetryDeviceLinks],
        (Duration::from_secs(180), Duration::from_secs(180))
    );
    assert_eq!(
        specs[&Job::HealthCheck],
        (Duration::from_secs(300), Duration::from_secs(330))
    );
    assert_eq!(
        specs[&Job::WindowedSignals],
        (Duration::from_secs(1800), Duration::from_secs(1800))
    );

    // Verify full driver startup + bounded shutdown with IMPLEMENTED_JOBS and IMPLEMENTED_STARTUP_STEPS.
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_test_jobs(
        dir.path(),
        HttpClient::default(),
        // A closed local port: the rates job of the started driver must not reach the internet.
        EndpointOverrides::new()
            .with_base(exchange_rates::OVERRIDE_CRYPTO_KEY, "http://127.0.0.1:9")
            .with_base(exchange_rates::OVERRIDE_FIAT_KEY, "http://127.0.0.1:9"),
        NotifyConfig::default(),
    );
    let stamps = ServerStoreStamps::new(store);
    let cfg = SchedulerConfig {
        enabled_jobs: Some(IMPLEMENTED_JOBS),
        updates_enabled: false,
        ..SchedulerConfig::default()
    };
    let (handle, owner) =
        driver_with_steps(cfg, IMPLEMENTED_STARTUP_STEPS, jobs, stamps, system_clock());
    let task = tokio::spawn(owner);
    let snap = handle.snapshot().await.unwrap();
    assert!(snap.next_at.contains_key(&Job::StaleWorkers));
    assert!(snap.next_at.contains_key(&Job::HealthCheck));
    assert!(snap.next_at.contains_key(&Job::RetryDeviceLinks));
    assert!(snap.next_at.contains_key(&Job::WindowedSignals));

    let shutdown_start = Instant::now();
    handle.shutdown();
    let report = task.await.unwrap();
    assert!(report.failed_steps.is_empty());
    assert!(
        shutdown_start.elapsed() < Duration::from_secs(2),
        "shutdown must complete in bounded time"
    );
}

#[tokio::test]
async fn proxied_copy_and_traffic_stall_alert_and_clear_on_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_test_jobs(
        dir.path(),
        HttpClient::default(),
        EndpointOverrides::new(),
        NotifyConfig::default(),
    );
    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let old_created = (now - ChronoDuration::hours(2))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    // Insert proxy 5
    let def_enc = store
        .fernet()
        .encrypt_value(&json!({"name": "nl-proxy"}).to_string())
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (5, ?1, '{}')",
                [&def_enc],
            )
        })
        .unwrap();

    // Two online Docker workers running honeygain (which declares docker.traffic_stall in catalog)
    // Worker 1 also has a missing proxied copy of earnapp through proxy 5.
    let c1 = json!([
        {"slug": "honeygain", "name": "cashpilot-honeygain", "status": "running", "deployed_by": "cashpilot", "instance": 1},
        {"slug": "earnapp", "name": "cashpilot-earnapp", "status": "running", "deployed_by": "cashpilot", "instance": 1}
    ])
    .to_string();
    let info1 = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "routes_read": true,
        "features": ["proxy_tunnel"],
        "proxied": []
    })
    .to_string();
    let w1 = insert_worker(
        &store,
        "cid-st-1",
        "box-1",
        "online",
        &hb,
        &c1,
        &info1,
        Some("enc:k"),
    );
    let w2 = insert_worker(
        &store,
        "cid-st-2",
        "box-2",
        "online",
        &hb,
        &c1,
        &info1,
        Some("enc:k"),
    );

    // Proxied copy row for earnapp on w1 through proxy 5 (missing from w1's proxied list!)
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, created_at) VALUES (5, ?1, 'earnapp', ?2)",
                params![w1, old_created],
            )
        })
        .unwrap();

    // Seed 24 whole hours of usage_hourly for honeygain:
    // w2 sends 50 MB/hr, w1 sends 0.1 MB/hr (< 5% of peer median >= 10 MB/hr).
    let last_hour = (now.timestamp().div_euclid(3600)) * 3600 - 3600;
    store
        .with_connection(|c| {
            for i in 0..24 {
                let h = last_hour - 3600 * i;
                c.execute(
                    "INSERT INTO usage_hourly (worker_id, container, hour, slug, tx_bytes, net_seconds)
                     VALUES (?1, 'cashpilot-honeygain', ?2, 'honeygain', 100000, 3600.0)",
                    params![w1, h],
                )?;
                c.execute(
                    "INSERT INTO usage_hourly (worker_id, container, hour, slug, tx_bytes, net_seconds)
                     VALUES (?1, 'cashpilot-honeygain', ?2, 'honeygain', 50000000, 3600.0)",
                    params![w2, h],
                )?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    // Sweep 1: triggers stall immediately (24h history), seeds proxied first_seen.
    assert_eq!(run_health_check_at(&jobs, now).await, Outcome::Success);
    let stall_alerts = store.list_alerts_by_kind("stall", 10).unwrap();
    assert_eq!(
        stall_alerts.len(),
        1,
        "expected stall alert for w1 honeygain"
    );
    assert_eq!(stall_alerts[0].subject, format!("cashpilot-honeygain@{w1}"));

    // Sweep 2 at +15 min: still inside 30 min grace -> NO proxied alert yet!
    let t_early = now + ChronoDuration::minutes(15);
    assert_eq!(run_health_check_at(&jobs, t_early).await, Outcome::Success);
    assert!(
        store.list_alerts_by_kind("proxied", 10).unwrap().is_empty(),
        "proxied copy down for 15 min must NOT alert before 30 min grace"
    );

    // Sweep 3 at +35 min: proxied copy past 30 min grace -> proxied alert!
    let t2 = now + ChronoDuration::minutes(35);
    assert_eq!(run_health_check_at(&jobs, t2).await, Outcome::Success);
    let proxied_alerts = store.list_alerts_by_kind("proxied", 10).unwrap();
    assert_eq!(proxied_alerts.len(), 1);
    assert_eq!(
        proxied_alerts[0].subject,
        format!("cashpilot-earnapp-p5@{w1}")
    );

    // Recovery: w1 carries 30 MB in the last whole hour AND reports proxied copy running!
    let info1_ok = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "routes_read": true,
        "features": ["proxy_tunnel"],
        "proxied": [
            {"proxy_id": 5, "slug": "earnapp", "status": "running", "tunnel_status": "running", "held": false}
        ]
    })
    .to_string();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET system_info = ?1 WHERE id = ?2",
                params![info1_ok, w1],
            )?;
            c.execute(
                "UPDATE usage_hourly SET tx_bytes = 30000000 WHERE worker_id = ?1 AND hour = ?2",
                params![w1, last_hour],
            )
        })
        .unwrap();

    assert_eq!(run_health_check_at(&jobs, t2).await, Outcome::Success);
    assert!(store.list_alerts_by_kind("stall", 10).unwrap().is_empty());
    assert!(store.list_alerts_by_kind("proxied", 10).unwrap().is_empty());
}

#[tokio::test]
async fn panic_in_one_job_does_not_stop_scheduler_or_other_jobs() {
    struct PanicAdapter {
        other_ran: Arc<AtomicUsize>,
    }

    impl Jobs for PanicAdapter {
        async fn step(&self, _: Step) -> Result<(), cashpilot_scheduler_runtime::Failed> {
            Ok(())
        }
        async fn run(&self, run: cashpilot_scheduler::Run) -> Outcome {
            if run.job == Job::WindowedSignals {
                panic!("simulated job panic");
            }
            self.other_ran.fetch_add(1, Ordering::SeqCst);
            Outcome::Success
        }
    }

    struct NoopStamps;
    impl cashpilot_scheduler_runtime::Stamps for NoopStamps {
        async fn restore(&self) -> cashpilot_scheduler::Restored {
            cashpilot_scheduler::Restored::default()
        }
        async fn save(
            &self,
            _: cashpilot_scheduler_runtime::Stamp,
        ) -> Result<(), cashpilot_scheduler_runtime::Failed> {
            Ok(())
        }
    }

    let other_ran = Arc::new(AtomicUsize::new(0));
    let adapter = PanicAdapter {
        other_ran: other_ran.clone(),
    };
    let cfg = SchedulerConfig {
        enabled_jobs: Some(&[Job::WindowedSignals, Job::ExchangeRates]),
        updates_enabled: false,
        ..SchedulerConfig::default()
    };
    let (handle, owner) = driver_with_steps(cfg, &[], adapter, NoopStamps, system_clock());
    let task = tokio::spawn(owner);
    // Both WindowedSignals (panics) and ExchangeRates (runs) are in BACKGROUND startup jobs.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let snap = handle
        .snapshot()
        .await
        .expect("scheduler must stay alive after panic");
    assert!(snap.next_at.contains_key(&Job::WindowedSignals));
    assert!(
        other_ran.load(Ordering::SeqCst) >= 1,
        "other job must still run despite sibling panic"
    );
    handle.shutdown();
    let _ = task.await.unwrap();
}

#[tokio::test]
async fn warm_collector_alerts_restores_retention_alerts() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_test_jobs(
        dir.path(),
        HttpClient::default(),
        EndpointOverrides::new(),
        NotifyConfig::default(),
    );
    let now = fixed_now();
    store
        .with_connection_mut(|conn| {
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![
                    "retention",
                    "honeygain",
                    "Data retention stopped because deleting old honeygain rows would change a report.",
                    now.to_rfc3339(),
                ],
            )
        })
        .unwrap();

    cashpilot_server_jobs::startup::warm_collector_alerts(&jobs);
    let inner = jobs.fleet.inner.lock().unwrap();
    assert!(
        inner.collection_has_run,
        "restoring a retention alert must mark collection_has_run"
    );
}

#[test]
fn all_constants_match_reference() {
    use cashpilot_server_jobs::fleet_state::{
        AUTO_RESTART_COOLDOWN_SECS, PROBE_STALE_SECONDS, SUSTAINED_RECOVERY_SWEEPS,
        WORKER_OFFLINE_PUSH_COOLDOWN,
    };
    use cashpilot_server_jobs::jobs::{
        activity_hourly::{
            ACTIVITY_BELL_LIMIT, SPIKE_BYTES_FLOOR, SPIKE_COOLDOWN_HOURS, SPIKE_MIN_HOURS,
            SPIKE_OPENS_FLOOR, SPIKE_RATIO,
        },
        health_check::{
            ACCOUNT_DISABLED_COOLDOWN_HOURS, CONTAINER_DOWN_GRACE_SECS, MISSING_GRACE_SECS,
            STALL_COOLDOWN_HOURS,
        },
        ip_checks::IPGEO_MAX_AGE_SECS,
        retry_device_links::{
            DEVICE_LINK_FIRST_RETRY_SECS, DEVICE_LINK_GIVE_UP_SECS, DEVICE_LINK_MAX_RETRY_SECS,
        },
        stale_workers::{
            PURGE_UNENROLLED_AFTER_SECS, STALE_ANDROID_WORKER_SECONDS, STALE_WORKER_SECONDS,
        },
        update_check::RELEASES_MAX_PAGES,
        windowed_signals::PROXIED_COPY_KEY,
    };
    use cashpilot_server_jobs::notify::NOTIFY_TIMEOUT;

    assert_eq!(CONTAINER_DOWN_GRACE_SECS, 30 * 60);
    assert_eq!(MISSING_GRACE_SECS, 30 * 60);
    assert_eq!(ACCOUNT_DISABLED_COOLDOWN_HOURS, 24 * 365);
    assert_eq!(STALL_COOLDOWN_HOURS, 24 * 365 * 10);
    assert_eq!(STALE_WORKER_SECONDS, 180);
    assert_eq!(STALE_ANDROID_WORKER_SECONDS, 45 * 60);
    assert_eq!(PURGE_UNENROLLED_AFTER_SECS, 3600);
    assert_eq!(SUSTAINED_RECOVERY_SWEEPS, 2);
    assert_eq!(WORKER_OFFLINE_PUSH_COOLDOWN, Duration::from_secs(6 * 3600));
    assert_eq!(AUTO_RESTART_COOLDOWN_SECS, 6.0 * 3600.0);
    assert_eq!(PROBE_STALE_SECONDS, 24.0 * 3600.0);
    assert_eq!(PROXIED_COPY_KEY, 1000);
    assert_eq!(DEVICE_LINK_FIRST_RETRY_SECS, 6 * 60);
    assert_eq!(DEVICE_LINK_MAX_RETRY_SECS, 4 * 3600);
    assert_eq!(DEVICE_LINK_GIVE_UP_SECS, 24 * 3600);
    assert_eq!(NOTIFY_TIMEOUT, Duration::from_secs(10));
    assert_eq!(RELEASES_MAX_PAGES, 10);
    assert_eq!(IPGEO_MAX_AGE_SECS, 7 * 86_400);
    assert_eq!(SPIKE_COOLDOWN_HOURS, 12);
    assert_eq!(SPIKE_MIN_HOURS, 72);
    assert_eq!(SPIKE_RATIO, 10.0);
    assert_eq!(SPIKE_BYTES_FLOOR, 1024.0 * 1024.0 * 1024.0);
    assert_eq!(SPIKE_OPENS_FLOOR, 2000.0);
    assert_eq!(ACTIVITY_BELL_LIMIT, 500);
}

#[tokio::test]
async fn health_alert_sweeps_keep_failed_push_retry_once_on_recovery_then_quiet() {
    use axum::{Router, http::StatusCode};
    use cashpilot_server_jobs::jobs::{
        health_check::run_health_check_at, stale_workers::run_stale_workers_at,
    };
    use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    let ntfy_status = Arc::new(AtomicU16::new(500));
    let ntfy_hits = Arc::new(AtomicUsize::new(0));
    let st = ntfy_status.clone();
    let h = ntfy_hits.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _srv = tokio::spawn(async move {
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
        let _ = axum::serve(listener, app).await;
    });
    let ntfy_url = format!("http://{addr}/alerts");

    let kinds = [
        "worker",
        "container",
        "missing",
        "proxied",
        "stall",
        "docker",
        "account_disabled",
    ];
    for kind in kinds {
        ntfy_status.store(500, Ordering::SeqCst);
        ntfy_hits.store(0, Ordering::SeqCst);

        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_test_jobs(
            dir.path(),
            HttpClient::default().with_retry_backoff(Duration::ZERO),
            EndpointOverrides::new(),
            NotifyConfig::default().with_ntfy(&ntfy_url),
        );
        let t0 = fixed_now();
        let hb_ok = t0.format("%Y-%m-%d %H:%M:%S").to_string();
        let down_at = (t0 - ChronoDuration::minutes(35)).to_rfc3339();
        let deployed_at = (t0 - ChronoDuration::hours(2))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();

        store
            .with_connection(|c| -> rusqlite::Result<()> {
                match kind {
                    "worker" => {
                        let stale_hb = (t0 - ChronoDuration::minutes(10))
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string();
                        c.execute(
                            "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat)
                             VALUES (1, 'box-w', 'http://127.0.0.1:9090', 'cid-w', 'online', ?1)",
                            [&stale_hb],
                        )?;
                    }
                    "container" => {
                        let containers = json!([{
                            "slug": "honeygain", "name": "cashpilot-honeygain",
                            "status": "exited", "deployed_by": "worker",
                            "instance": 1, "finished_at": down_at, "exit_code": 1, "restart_policy": "no"
                        }])
                        .to_string();
                        c.execute(
                            "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, containers, system_info)
                             VALUES (1, 'box-c', 'http://127.0.0.1:9090', 'cid-c', 'online', ?1, ?2, '{\"docker_available\":true}')",
                            rusqlite::params![&hb_ok, &containers],
                        )?;
                    }
                    "missing" => {
                        let sys = json!({
                            "docker_available": true,
                            "containers_listed": true,
                            "proxied_listed": true,
                            "routes_read": true,
                            "features": ["proxy_tunnel"],
                            "proxied": []
                        })
                        .to_string();
                        c.execute(
                            "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, containers, system_info)
                             VALUES (1, 'box-m', 'http://127.0.0.1:9090', 'cid-m', 'online', ?1, '[]', ?2)",
                            rusqlite::params![&hb_ok, &sys],
                        )?;
                        c.execute(
                            "INSERT INTO deployments (slug, container_id, status, deployed_at)
                             VALUES ('earnapp', 'abc', 'running', ?1)",
                            [&deployed_at],
                        )?;
                        c.execute(
                            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                             VALUES ('earnapp', 1, '', ?1)",
                            [&deployed_at],
                        )?;
                    }
                    "proxied" => {
                        let sys = json!({
                            "docker_available": true,
                            "containers_listed": true,
                            "proxied_listed": true,
                            "routes_read": true,
                            "features": ["proxy_tunnel"],
                            "proxied": []
                        })
                        .to_string();
                        let containers = json!([{
                            "slug": "earnapp", "name": "cashpilot-earnapp",
                            "status": "running", "deployed_by": "cashpilot", "instance": 1
                        }])
                        .to_string();
                        c.execute(
                            "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, containers, system_info, api_key_enc)
                             VALUES (1, 'box-p', 'http://127.0.0.1:9090', 'cid-p', 'online', ?1, ?2, ?3, 'enc:k')",
                            rusqlite::params![&hb_ok, &containers, &sys],
                        )?;
                        let def_enc = store
                            .fernet()
                            .encrypt_value(
                                &json!({"name": "px7", "kind": "socks5", "host": "127.0.0.1", "port": 1080})
                                    .to_string(),
                            )
                            .unwrap();
                        c.execute(
                            "INSERT INTO proxies (id, definition_encrypted, state) VALUES (7, ?1, '{}')",
                            [&def_enc],
                        )?;
                        c.execute(
                            "INSERT INTO proxied_copies (proxy_id, worker_id, slug, created_at) VALUES (7, 1, 'earnapp', ?1)",
                            [&deployed_at],
                        )?;
                    }
                    "stall" => {
                        let containers = json!([{
                            "slug": "honeygain", "name": "cashpilot-honeygain",
                            "status": "running", "deployed_by": "cashpilot", "instance": 1
                        }])
                        .to_string();
                        let sys = json!({
                            "docker_available": true,
                            "containers_listed": true,
                            "proxied_listed": true,
                            "routes_read": true,
                            "features": ["proxy_tunnel"],
                            "proxied": []
                        })
                        .to_string();
                        c.execute(
                            "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, containers, system_info)
                             VALUES (1, 'box-s1', 'http://127.0.0.1:9090', 'cid-s1', 'online', ?1, ?2, ?3)",
                            rusqlite::params![&hb_ok, &containers, &sys],
                        )?;
                        c.execute(
                            "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, containers, system_info)
                             VALUES (2, 'box-s2', 'http://127.0.0.1:9091', 'cid-s2', 'online', ?1, ?2, ?3)",
                            rusqlite::params![&hb_ok, &containers, &sys],
                        )?;
                        let last_hour = (t0.timestamp().div_euclid(3600)) * 3600 - 3600;
                        for i in 0..24 {
                            let h = last_hour - 3600 * i;
                            c.execute(
                                "INSERT INTO usage_hourly (worker_id, container, hour, slug, tx_bytes, net_seconds)
                                 VALUES (1, 'cashpilot-honeygain', ?1, 'honeygain', 100000, 3600.0)",
                                [h],
                            )?;
                            c.execute(
                                "INSERT INTO usage_hourly (worker_id, container, hour, slug, tx_bytes, net_seconds)
                                 VALUES (2, 'cashpilot-honeygain', ?1, 'honeygain', 50000000, 3600.0)",
                                [h],
                            )?;
                        }
                    }
                    "docker" => {
                        let sys = json!({
                            "docker_available": false,
                            "docker_unreachable_for": 1900,
                            "docker_access": "proxy"
                        })
                        .to_string();
                        c.execute(
                            "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, containers, system_info)
                             VALUES (1, 'box-d', 'http://127.0.0.1:9090', 'cid-d', 'online', ?1, '[]', ?2)",
                            rusqlite::params![&hb_ok, &sys],
                        )?;
                    }
                    "account_disabled" => {
                        let containers = json!([{
                            "slug": "pawns", "name": "cashpilot-pawns",
                            "status": "exited", "deployed_by": "worker",
                            "instance": 1, "finished_at": down_at, "fatal": "account_disabled", "fatal_at": down_at
                        }])
                        .to_string();
                        c.execute(
                            "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, containers, system_info)
                             VALUES (1, 'box-a', 'http://127.0.0.1:9090', 'cid-a', 'online', ?1, ?2, '{\"docker_available\":true}')",
                            rusqlite::params![&hb_ok, &containers],
                        )?;
                    }
                    _ => unreachable!(),
                }
                Ok(())
            })
            .unwrap();

        let run_sweep = |step_min: i64| {
            let jobs = jobs.clone();
            let store = store.clone();
            async move {
                let ts = t0 + ChronoDuration::minutes(step_min);
                if kind == "worker" {
                    run_stale_workers_at(&jobs, ts, std::time::Instant::now()).await;
                } else {
                    let hb = ts.format("%Y-%m-%d %H:%M:%S").to_string();
                    store
                        .with_connection(|c| {
                            c.execute("UPDATE workers SET last_heartbeat = ?1", [&hb])
                        })
                        .unwrap();
                    run_health_check_at(&jobs, ts).await;
                }
                jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
            }
        };

        // Kinds with a 30-minute first-seen grace need one warm-up sweep before t0.
        if matches!(kind, "missing" | "proxied") {
            run_sweep(-35).await;
            assert_eq!(ntfy_hits.load(Ordering::SeqCst), 0);
        }

        // Sweep 1 (target down): pushed once, row stays in alerts with push_pending = true.
        run_sweep(0).await;
        assert_eq!(
            ntfy_hits.load(Ordering::SeqCst),
            1,
            "{kind}: sweep 1 must attempt push"
        );
        let rows1 = store.list_alerts_by_kind(kind, 10).unwrap();
        assert_eq!(
            rows1.len(),
            1,
            "{kind}: sweep 1 must keep alert row in bell"
        );
        assert!(
            rows1[0].push_pending,
            "{kind}: sweep 1 must keep push_pending = true"
        );

        // Sweep 2 (+5m, target still down): pushed again.
        run_sweep(5).await;
        assert_eq!(
            ntfy_hits.load(Ordering::SeqCst),
            2,
            "{kind}: sweep 2 must retry push while target fails"
        );

        // Sweep 3 (+10m, target recovers): pushed once, push_pending cleared.
        ntfy_status.store(200, Ordering::SeqCst);
        run_sweep(10).await;
        assert_eq!(
            ntfy_hits.load(Ordering::SeqCst),
            3,
            "{kind}: sweep 3 must deliver once after target recovers"
        );
        let rows3 = store.list_alerts_by_kind(kind, 10).unwrap();
        assert_eq!(rows3.len(), 1, "{kind}: alert row must stay in bell");
        assert!(
            !rows3[0].push_pending,
            "{kind}: sweep 3 must clear push_pending after delivery"
        );

        // Sweep 4 (+15m, problem stays): quiet, no second push.
        run_sweep(15).await;
        assert_eq!(
            ntfy_hits.load(Ordering::SeqCst),
            3,
            "{kind}: sweep 4 must stay quiet after delivery"
        );
    }
}

#[tokio::test]
async fn the_alert_for_a_node_the_worker_keeps_stopped_says_why_and_what_to_do() {
    let held = "its last deploy from CashPilot Club failed";
    let coded = json!({"code": "reason.held.failed_deploy", "params": {}});
    // An older worker sends the sentence alone.
    for (reason, says) in [
        (json!({"held": "x", "held_reason": coded}), held),
        (json!({"held": held}), held),
        (json!({}), "fence"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_test_jobs(
            dir.path(),
            HttpClient::default(),
            EndpointOverrides::new(),
            NotifyConfig::default(),
        );
        let now = fixed_now();
        let mut node = json!({"slug": "mysterium", "name": "cashpilot-mysterium",
            "status": "exited", "deployed_by": "worker", "instance": 1, "restart_policy": "no",
            "finished_at": (now - ChronoDuration::minutes(35)).to_rfc3339()});
        for (key, value) in reason.as_object().unwrap() {
            node[key] = value.clone();
        }
        insert_worker(
            &store,
            "cid-held",
            "box",
            "online",
            &now.format("%Y-%m-%d %H:%M:%S").to_string(),
            &json!([node]).to_string(),
            r#"{"docker_available": true, "containers_listed": true}"#,
            Some("enc:k"),
        );
        assert_eq!(run_health_check_at(&jobs, now).await, Outcome::Success);
        let alerts = store.list_alerts_by_kind("container", 10).unwrap();
        assert_eq!(alerts.len(), 1, "{reason}");
        let text = &alerts[0].message;
        assert!(text.contains(says), "{reason}: {text}");
        assert_eq!(text.contains("The worker keeps it stopped"), says == held);
        // Docker does not restart it, so that advice would be wrong here.
        assert!(!text.contains("unless-stopped"), "{text}");
        if reason.get("held_reason").is_some() {
            assert!(text.contains("Redeploy it from the CashPilot Club dashboard"));
        }
    }
}
