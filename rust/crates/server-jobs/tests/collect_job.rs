//! End-to-end tests for the full earnings collection job (`run_collect`) and
//! `NetworkStatsState` over real local HTTP and TLS fake providers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_scheduler::Outcome;
use cashpilot_server_jobs::jobs::collect::{
    COLLECTION_CONCURRENCY, COLLECTION_LOCK_SKIP_ERROR_THRESHOLD, COLLECTION_STALE_FACTOR,
    DEFAULT_COLLECTION_TIMEOUT_CAP_SECS, FLATLINE_COOLDOWN_HOURS, MAX_ALERT_ERROR_LEN,
    NODE_EARNINGS_TIMEOUT, collection_timeout_seconds, run_collect,
};
use cashpilot_server_jobs::network_stats::{
    BACKOFF_SECS, CACHE_TTL_SECS, KNOWN, REWARD_BLOCKS, TIMEOUT as NETWORK_STATS_TIMEOUT,
    UNREACHABLE, UNSUPPORTED, expected_btc_per_day, resolve_bitcoin_endpoint,
};
use cashpilot_server_jobs::startup::warm_collector_alerts;
use cashpilot_server_jobs::{
    NetworkStatsState, NotifyConfig, ServerJobs, WorkerCaller, WorkerJsonFuture,
    WorkerRestartFuture,
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio_rustls::TlsAcceptor;

fn open_temp_store() -> (TempDir, ServerStore) {
    let dir = TempDir::new().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    (dir, store)
}

async fn spawn_http(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

#[allow(deprecated)]
async fn spawn_tls_json(
    handler: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
) -> (String, Vec<u8>) {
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
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let Ok(tls_stream) = acceptor.accept(stream).await else {
                    return;
                };
                let io = TokioIo::new(tls_stream);
                let svc = service_fn(move |req: hyper::Request<Incoming>| {
                    let handler = handler.clone();
                    async move {
                        let path = req.uri().path().to_owned();
                        let (code, body) = handler(&path);
                        let bytes = serde_json::to_vec(&body).unwrap();
                        let resp = hyper::Response::builder()
                            .status(code)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from(bytes)))
                            .unwrap();
                        Ok::<_, std::convert::Infallible>(resp)
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });

    (format!("https://localhost:{port}"), ca_pem)
}

async fn spawn_webhook_capture() -> (String, Arc<Mutex<Vec<Value>>>) {
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new()
        .route(
            "/hook",
            post(
                |State(cap): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    cap.lock().unwrap().push(body);
                    StatusCode::OK
                },
            ),
        )
        .with_state(captured.clone());
    let base = spawn_http(router).await;
    (format!("{base}/hook"), captured)
}

fn make_jobs(
    store: ServerStore,
    client: HttpClient,
    overrides: EndpointOverrides,
    webhook: Option<String>,
) -> ServerJobs {
    let settings = ServerSettings::read(&Env::default()).into_result().unwrap();
    let mut jobs = ServerJobs::new(store, settings, client, overrides);
    if let Some(url) = webhook {
        jobs = jobs.with_notify(NotifyConfig::default().with_webhook(url));
    }
    jobs
}

/// Build a catalog clone with `slug` forced to `status: active` so tests that
/// exercise non-discontinued behaviour using a retired service as a fixture keep
/// exercising their exact code path.
fn catalog_with_active(
    base: &cashpilot_catalog::Catalog,
    slug: &str,
) -> Arc<cashpilot_catalog::Catalog> {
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
    Arc::new(
        cashpilot_catalog::Catalog::load_entries(refs, cashpilot_bundled_assets::ratings_yml())
            .expect("override catalog must load"),
    )
}

#[test]
fn collection_constants_match_reference() {
    assert_eq!(COLLECTION_CONCURRENCY, 8);
    assert_eq!(COLLECTION_LOCK_SKIP_ERROR_THRESHOLD, 2);
    assert_eq!(FLATLINE_COOLDOWN_HOURS, 24 * 365 * 10);
    assert_eq!(NODE_EARNINGS_TIMEOUT, Duration::from_secs(20));
    assert_eq!(DEFAULT_COLLECTION_TIMEOUT_CAP_SECS, 600.0);
    assert_eq!(COLLECTION_STALE_FACTOR, 2.5);
    assert_eq!(MAX_ALERT_ERROR_LEN, 200);
    assert_eq!(CACHE_TTL_SECS, 3600);
    assert_eq!(BACKOFF_SECS, 600);
    assert_eq!(NETWORK_STATS_TIMEOUT, Duration::from_secs(5));
    assert_eq!(REWARD_BLOCKS, 144);
    assert_eq!(collection_timeout_seconds(60, None), 600.0);
    assert_eq!(collection_timeout_seconds(10, None), 480.0);
    assert_eq!(collection_timeout_seconds(10, Some(580.0)), 540.0);
}

#[tokio::test]
async fn tls_first_run_payout_detection_withdrawal_and_currency_change() {
    let (_dir, store) = open_temp_store();
    let balance = Arc::new(Mutex::new(25.0_f64));
    let bal_clone = balance.clone();
    let (tls_base, ca_pem) = spawn_tls_json(move |path| {
        if path.ends_with("/api/app_user/get_balance") {
            let cur = *bal_clone.lock().unwrap();
            (200, json!({"data": {"balance": cur}}))
        } else {
            (404, json!({}))
        }
    })
    .await;

    let (hook_url, pushes) = spawn_webhook_capture().await;
    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), &ca_pem)
        .unwrap()
        .with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("traffmonetizer", &tls_base);
    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tm-token-1")
        .unwrap();

    let jobs = make_jobs(store.clone(), client, overrides, Some(hook_url));

    // 1. First run without history: stores balance, no payout detected.
    let out1 = run_collect(&jobs, None).await;
    assert_eq!(
        out1,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 1
        }
    );
    let payouts_after_1: i64 = store
        .with_connection(|c| c.query_row("SELECT COUNT(*) FROM payouts", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(payouts_after_1, 0);

    // 2. Small balance drop below threshold ($10 min for Traffmonetizer): no payout.
    *balance.lock().unwrap() = 20.0;
    run_collect(&jobs, None).await;
    let payouts_after_2: i64 = store
        .with_connection(|c| c.query_row("SELECT COUNT(*) FROM payouts", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(payouts_after_2, 0);

    // 3. Large balance drop >= $10: probable payout recorded (confirmed = 0), alerted + pushed.
    *balance.lock().unwrap() = 5.0;
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;

    let (amount, confirmed): (f64, i64) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT amount, confirmed FROM payouts WHERE platform = 'traffmonetizer'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(amount, 15.0);
    assert_eq!(confirmed, 0);
    let payout_alerts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'payout' AND subject = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(payout_alerts, 1);
    assert!(
        pushes
            .lock()
            .unwrap()
            .iter()
            .any(|p| p["kind"] == "payout" && p["subject"] == "traffmonetizer")
    );

    // 4. Subsequent run with same balance: pending payout stays in DB for the bell.
    run_collect(&jobs, None).await;
    let pending_payouts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM payouts WHERE platform = 'traffmonetizer' AND confirmed = 0",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(pending_payouts, 1);

    // 5. Balance recovers (+15): probable payout is withdrawn and payout alert cleared.
    *balance.lock().unwrap() = 20.0;
    run_collect(&jobs, None).await;
    let payouts_after_recover: i64 = store
        .with_connection(|c| c.query_row("SELECT COUNT(*) FROM payouts", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(payouts_after_recover, 0);

    // 6. Currency change: if previous row had a different currency (e.g. EUR), a drop triggers no payout.
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE earnings SET currency = 'EUR', balance = 50.0 WHERE platform = 'traffmonetizer'",
                [],
            )
        })
        .unwrap();
    *balance.lock().unwrap() = 1.0;
    run_collect(&jobs, None).await;
    let payouts_after_cur: i64 = store
        .with_connection(|c| c.query_row("SELECT COUNT(*) FROM payouts", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(payouts_after_cur, 0);
}

#[tokio::test]
async fn two_accounts_and_account_change_during_run_keeps_unverified_alerts() {
    let (_dir, store) = open_temp_store();
    let gate = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let pause = Arc::new(Mutex::new(false));

    let gate_c = gate.clone();
    let entered_c = entered.clone();
    let pause_c = pause.clone();
    let balance = Arc::new(Mutex::new(10.0_f64));
    let bal_c = balance.clone();

    let router = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let gate_c = gate_c.clone();
            let entered_c = entered_c.clone();
            let pause_c = pause_c.clone();
            let bal_c = bal_c.clone();
            async move {
                if *pause_c.lock().unwrap() {
                    entered_c.notify_one();
                    gate_c.notified().await;
                }
                let val = *bal_c.lock().unwrap();
                Json(json!({"data": {"balance": val}}))
            }
        }),
    );
    let base = spawn_http(router).await;
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("traffmonetizer", &base);
    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "account-A-token")
        .unwrap();

    let jobs = make_jobs(store.clone(), client, overrides, None);

    // Account A first run.
    run_collect(&jobs, None).await;
    // Seed an existing collector alert in live bell to verify `keep_unverified_alerts`.
    jobs.fleet.set_collector_alerts_with_disabled(
        vec![cashpilot_server_jobs::LiveBellEntry::simple(
            "collector",
            "traffmonetizer",
            "earlier error",
        )],
        &jobs.catalog,
    );

    // Pause mid-run and switch config to account B (retiring account A's collector_account row).
    *pause.lock().unwrap() = true;
    *balance.lock().unwrap() = 99.0;
    let jobs_bg = jobs.clone();
    let handle = tokio::spawn(async move { run_collect(&jobs_bg, None).await });
    entered.notified().await;

    store
        .with_connection(|c| {
            c.execute(
                "DELETE FROM collector_accounts WHERE platform = 'traffmonetizer'",
                [],
            )
        })
        .unwrap();
    store
        .set_config("traffmonetizer_token", "account-B-token")
        .unwrap();
    gate.notify_one();
    handle.await.unwrap();

    // The 99.0 reading for account A must be discarded, and the prior alert kept.
    let balances: Vec<f64> = store
        .with_connection(|c| {
            let mut stmt = c
                .prepare("SELECT balance FROM earnings WHERE platform = 'traffmonetizer'")
                .unwrap();
            Ok::<Vec<f64>, rusqlite::Error>(
                stmt.query_map([], |r| r.get::<_, f64>(0))
                    .unwrap()
                    .flatten()
                    .collect(),
            )
        })
        .unwrap();
    assert_eq!(balances, vec![10.0]);
    assert!(
        jobs.fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "collector" && a.platform == "traffmonetizer")
    );

    // Now collect for account B cleanly: two distinct account_id rows exist in earnings.
    *pause.lock().unwrap() = false;
    *balance.lock().unwrap() = 3.5;
    run_collect(&jobs, None).await;
    let distinct_accounts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(DISTINCT account_id) FROM earnings WHERE platform = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(distinct_accounts, 2);
}

#[tokio::test]
async fn login_clear_during_run_drops_result_and_alerts() {
    let (_dir, store) = open_temp_store();
    let gate = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let gate_c = gate.clone();
    let entered_c = entered.clone();

    let router = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let gate_c = gate_c.clone();
            let entered_c = entered_c.clone();
            async move {
                entered_c.notify_one();
                gate_c.notified().await;
                Json(json!({"data": {"balance": 42.0}}))
            }
        }),
    );
    let base = spawn_http(router).await;
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("traffmonetizer", &base);
    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "clear-me-token")
        .unwrap();

    let jobs = make_jobs(store.clone(), client, overrides, None);
    let jobs_bg = jobs.clone();
    let handle = tokio::spawn(async move { run_collect(&jobs_bg, None).await });

    entered.notified().await;
    {
        let _guard = jobs.fleet.login_clear_lock.lock().await;
        jobs.fleet.bump_login_clear("traffmonetizer");
        store
            .with_connection(|c| {
                c.execute("DELETE FROM config WHERE key = 'traffmonetizer_token'", [])
            })
            .unwrap();
        jobs.fleet.prune_cleared_bell_alerts("traffmonetizer");
    }
    gate.notify_one();
    handle.await.unwrap();

    let count: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM earnings WHERE platform = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(count, 0, "cleared login must not store earnings");
    assert!(
        !jobs
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.platform == "traffmonetizer")
    );
}

#[tokio::test]
async fn credential_in_error_is_redacted_everywhere_and_spanish_translation() {
    let (_dir, store) = open_temp_store();
    let (hook_url, pushes) = spawn_webhook_capture().await;
    let redacted_value = ["hide", "this", "login", "value"].join("-");

    let redacted_c = redacted_value.clone();
    let router = Router::new().route(
        "/v1/statsnap/{addr}",
        get(move || {
            let s = redacted_c.clone();
            async move {
                Json(json!({
                    "error": format!("boom ?token={s} Bearer {s} Illegal header value b'{s}'")
                }))
            }
        }),
    );
    let base = spawn_http(router).await;
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("ocean", &base);
    store.save_deployment("ocean", "external", "{}").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();

    let jobs = make_jobs(store.clone(), client, overrides, Some(hook_url));
    jobs.health.lock().unwrap().background_locale = "es".to_owned();

    // First failure: records redacted alert, pushes once in Spanish.
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;

    let stored_msg: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT message FROM alerts WHERE kind = 'collector' AND subject = 'ocean'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        !stored_msg.contains(&redacted_value),
        "secret leaked to DB: {stored_msg}"
    );
    assert!(stored_msg.contains("<redacted>"));

    let bell = jobs.fleet.collector_alerts_snapshot();
    assert!(bell.iter().all(|a| !a.error.contains(&redacted_value)));

    let sent = pushes.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let push_msg = sent[0]["message"].as_str().unwrap();
    let push_title = sent[0]["title"].as_str().unwrap();
    assert!(
        !push_msg.contains(&redacted_value),
        "secret leaked to push: {push_msg}"
    );
    assert!(
        push_title.contains("ha fallado") || push_title.contains("cambió"),
        "expected Spanish title, got: {push_title}"
    );

    // Second failure: deduped, must NOT push again.
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;
    assert_eq!(pushes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn account_disabled_suppresses_collector_push_and_restores_across_restart() {
    let (_dir, store) = open_temp_store();
    let (hook_url, pushes) = spawn_webhook_capture().await;
    let disabled = Arc::new(Mutex::new(true));
    let dis_c = disabled.clone();

    let router = Router::new().route(
        "/v1/statsnap/{addr}",
        get(move || {
            let dis_c = dis_c.clone();
            async move {
                if *dis_c.lock().unwrap() {
                    Json(json!({"error": "Account disabled by provider"}))
                } else {
                    Json(json!({"result": {"unpaid": "0.01", "hashrate_300s": "1000"}}))
                }
            }
        }),
    );
    let base = spawn_http(router).await;
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("ocean", &base);
    store.save_deployment("ocean", "external", "{}").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();

    let jobs = make_jobs(
        store.clone(),
        client.clone(),
        overrides.clone(),
        Some(hook_url.clone()),
    );
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;

    // Live collector bell suppresses `collector` for disabled slug; DB holds `account_disabled` and NO collector push sent.
    let bell = jobs.fleet.collector_alerts_snapshot();
    assert!(
        !bell
            .iter()
            .any(|a| a.kind == "collector" && a.platform == "ocean")
    );
    assert!(
        jobs.fleet
            .inner
            .lock()
            .unwrap()
            .account_disabled
            .contains_key("ocean")
    );
    let disabled_rows: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'account_disabled' AND subject = 'ocean'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(disabled_rows, 1);
    let sent = pushes.lock().unwrap().clone();
    assert!(sent.iter().all(|p| p["kind"] != "collector"));
    assert!(sent.iter().any(|p| p["kind"] == "account_disabled"));

    // Simulate server restart: new ServerJobs instance + warm_collector_alerts restores it.
    let jobs2 = make_jobs(store.clone(), client, overrides, Some(hook_url));
    warm_collector_alerts(&jobs2);
    assert!(
        jobs2
            .fleet
            .inner
            .lock()
            .unwrap()
            .account_disabled
            .contains_key("ocean")
    );

    // Recovery: good reading clears account_disabled.
    *disabled.lock().unwrap() = false;
    run_collect(&jobs2, None).await;
    assert!(
        !jobs2
            .fleet
            .inner
            .lock()
            .unwrap()
            .account_disabled
            .contains_key("ocean")
    );
    let disabled_rows_after: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'account_disabled' AND subject = 'ocean'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(disabled_rows_after, 0);
}

struct MockWorkerCaller {
    response: Value,
}

impl WorkerCaller for MockWorkerCaller {
    fn get_json(
        &self,
        _worker_id: i64,
        _path: String,
        _query: Vec<(String, String)>,
        _timeout: Duration,
    ) -> WorkerJsonFuture {
        let resp = self.response.clone();
        Box::pin(async move { Ok(resp) })
    }

    fn restart_copy(
        &self,
        _worker_id: i64,
        _slug: String,
        _instance: i64,
        _proxy_id: Option<i64>,
    ) -> WorkerRestartFuture {
        Box::pin(async move { Ok(()) })
    }
}

#[tokio::test]
async fn node_readings_store_worker_and_account_id_and_reject_bad_uuid() {
    let (_dir, store) = open_temp_store();
    let router = Router::new()
        .route(
            "/auth/login",
            post(|| async { Json(json!({"accessToken": "tok", "refreshToken": "ref"})) }),
        )
        .route(
            "/node",
            get(|| async {
                Json(json!({
                    "nodes": [{"identity": "0xnodegood", "nodeStatus": {"online": true}}]
                }))
            }),
        );
    let base = spawn_http(router).await;
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("mysterium", &base);

    store.save_deployment("mysterium", "running", "{}").unwrap();
    store
        .set_config("mysterium_email", "u@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (11, 'box-1', 'cid-box-1', 'http://box1', 'online',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]',
                         '{\"docker_available\":true}',
                         '2099-01-01 00:00:00')",
                [],
            )
        })
        .unwrap();

    let jobs = make_jobs(store.clone(), client, overrides, None);
    let good_uuid = "11111111-1111-4111-8111-111111111111";
    let _ = jobs.worker_caller.set(Arc::new(MockWorkerCaller {
        response: json!({
            "nodes": [
                {
                    "slug": "mysterium",
                    "node": "0xnodegood",
                    "balance": 1.5,
                    "lifetime": 10.0,
                    "account_id": good_uuid,
                    "settled_net": 7.0,
                    "settled_fees": 1.5
                },
                {
                    "slug": "mysterium",
                    "node": "0xnodebaduuid",
                    "balance": 2.0,
                    "lifetime": 5.0,
                    "account_id": "not-a-uuid4"
                }
            ]
        }),
    }));

    let out = run_collect(&jobs, None).await;
    assert_eq!(
        out,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 1
        }
    );

    let (worker_id, account_id, node): (i64, String, String) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT worker_id, account_id, node FROM node_sources WHERE platform = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(worker_id, 11);
    assert_eq!(account_id, good_uuid);
    assert_eq!(node, "0xnodegood");

    let node_count: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM node_earnings WHERE platform = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(node_count, 1, "bad UUIDv4 node must be rejected");
}

#[tokio::test]
async fn pool_hashrate_and_bitcoin_network_stats_cache_backoff_and_clear() {
    let (_dir, store) = open_temp_store();
    let mode = Arc::new(Mutex::new(0usize)); // 0=hashrate, 1=missing hashrate, 2=error
    let mode_c = mode.clone();
    let ocean_router = Router::new().route(
        "/v1/statsnap/{addr}",
        get(move || {
            let m = *mode_c.lock().unwrap();
            async move {
                match m {
                    0 => Json(
                        json!({"result": {"unpaid": "0.01", "hashrate_300s": "1000000000000"}}),
                    ),
                    1 => Json(json!({"result": {"unpaid": "0.02"}})),
                    _ => Json(json!({"error": "upstream down"})),
                }
            }
        }),
    );
    let ocean_base = spawn_http(ocean_router).await;

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = hits.clone();
    let stats_fail = Arc::new(Mutex::new(false));
    let fail_c = stats_fail.clone();
    let stats_router = Router::new()
        .route(
            "/v1/mining/hashrate/3d",
            get({
                let hits_c = hits_c.clone();
                let fail_c = fail_c.clone();
                move || {
                    let h = hits_c.clone();
                    let f = fail_c.clone();
                    async move {
                        h.fetch_add(1, Ordering::SeqCst);
                        if *f.lock().unwrap() {
                            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({})));
                        }
                        (
                            StatusCode::OK,
                            Json(json!({"currentDifficulty": 100_000_000_000.0})),
                        )
                    }
                }
            }),
        )
        .route(
            "/v1/mining/reward-stats/144",
            get(|| async {
                Json(json!({
                    "totalReward": 45_000_000_000_i64,
                    "startBlock": 900_000,
                    "endBlock": 900_143
                }))
            }),
        );
    let stats_base = spawn_http(stats_router).await;

    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("ocean", &ocean_base);
    store.save_deployment("ocean", "external", "{}").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();

    let jobs = make_jobs(store, client.clone(), overrides, None);

    // Good read stores pool hashrate.
    run_collect(&jobs, None).await;
    let snap = jobs.network_stats.pool_hashrate_snapshot();
    assert_eq!(snap["ocean"].hashrate_hs, 1_000_000_000_000.0);

    // Missing hashrate removes old value.
    *mode.lock().unwrap() = 1;
    run_collect(&jobs, None).await;
    assert!(
        !jobs
            .network_stats
            .pool_hashrate_snapshot()
            .contains_key("ocean")
    );

    // Restore then error removes old value.
    *mode.lock().unwrap() = 0;
    run_collect(&jobs, None).await;
    assert!(
        jobs.network_stats
            .pool_hashrate_snapshot()
            .contains_key("ocean")
    );
    *mode.lock().unwrap() = 2;
    run_collect(&jobs, None).await;
    assert!(
        !jobs
            .network_stats
            .pool_hashrate_snapshot()
            .contains_key("ocean")
    );

    // Bitcoin network stats: disabled -> unsupported; valid -> known & cached; error -> backoff.
    jobs.network_stats
        .set_endpoint_override(Some(String::new()));
    let off = jobs.network_stats.bitcoin(&client, "en").await;
    assert_eq!(off["state"], UNSUPPORTED);

    jobs.network_stats.set_endpoint_override(Some(stats_base));
    let first = jobs.network_stats.bitcoin(&client, "en").await;
    assert_eq!(first["state"], KNOWN);
    assert_eq!(first["reward_blocks"], 144);
    assert!(
        expected_btc_per_day(
            1e12,
            first["difficulty"].as_f64().unwrap(),
            first["reward_btc_per_block"].as_f64().unwrap()
        ) > 0.0
    );
    let second = jobs.network_stats.bitcoin(&client, "en").await;
    assert_eq!(second, first);
    assert_eq!(hits.load(Ordering::SeqCst), 1, "second call must hit cache");

    jobs.network_stats.reset_state();
    *stats_fail.lock().unwrap() = true;
    let err1 = jobs.network_stats.bitcoin(&client, "en").await;
    assert_eq!(err1["state"], UNREACHABLE);
    let hits_before_backoff = hits.load(Ordering::SeqCst);
    let err2 = jobs.network_stats.bitcoin(&client, "en").await;
    assert_eq!(err2["state"], UNREACHABLE);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        hits_before_backoff,
        "must back off"
    );
}

/// The worked example of 3.x: 1 TH/s earned 46.9 satoshi a day at this difficulty and reward.
#[test]
fn the_expected_bitcoin_follows_the_hashrate() {
    let sats = |hashrate| {
        expected_btc_per_day(
            hashrate,
            134_823_837_323_272.7,
            45_263_587_901.0 / 144.0 / 1e8,
        ) * 1e8
    };
    assert!((sats(1e12) - 46.9).abs() < 0.05, "{}", sats(1e12));
    assert!((sats(1.2e12) - 1.2 * sats(1e12)).abs() < 1e-6);
}

#[test]
fn an_own_bitcoin_explorer_keeps_its_path_and_is_named_as_the_source() {
    assert_eq!(
        resolve_bitcoin_endpoint(Some("https://node.example/mempool/api/")),
        Ok((
            "https://node.example/mempool/api".to_owned(),
            "node.example".to_owned()
        ))
    );
    let off = resolve_bitcoin_endpoint(Some("")).unwrap_err();
    assert!(off.contains("CASHPILOT_ONCHAIN_URL_BITCOIN"), "{off}");
}

#[tokio::test]
async fn network_figures_that_cannot_be_used_are_unreachable_and_never_zero() {
    let good = json!({"currentDifficulty": 134_823_837_323_272.7});
    let rewards = json!({
        "startBlock": 977_385, "endBlock": 977_528, "totalReward": "45263587901"
    });
    let with = |key: &str, value: Value| {
        let mut changed = rewards.clone();
        changed[key] = value;
        changed
    };
    let cases = [
        (good.clone(), rewards.clone(), KNOWN),
        (
            json!({"currentDifficulty": 0}),
            rewards.clone(),
            UNREACHABLE,
        ),
        (
            json!({"currentDifficulty": "nan"}),
            rewards.clone(),
            UNREACHABLE,
        ),
        (json!({}), rewards.clone(), UNREACHABLE),
        (good.clone(), with("totalReward", json!("abc")), UNREACHABLE),
        (good.clone(), with("endBlock", json!(977_000)), UNREACHABLE),
        (good.clone(), with("startBlock", json!(true)), UNREACHABLE),
        (good.clone(), json!([]), UNREACHABLE),
    ];
    for (hashrate, rewards, want) in cases {
        let case = format!("{hashrate} {rewards}");
        let base = spawn_http(
            Router::new()
                .route(
                    "/v1/mining/hashrate/3d",
                    get(move || async move { Json(hashrate) }),
                )
                .route(
                    "/v1/mining/reward-stats/144",
                    get(move || async move { Json(rewards) }),
                ),
        )
        .await;
        let stats = NetworkStatsState::new();
        stats.set_endpoint_override(Some(base));
        let out = stats.bitcoin(&HttpClient::default(), "en").await;
        assert_eq!(out["state"], want, "{case}");
        assert_eq!(out.get("difficulty").is_some(), want == KNOWN, "{case}");
    }
}

#[tokio::test]
async fn hanging_provider_does_not_block_other_collectors_and_lock_skip_alerts() {
    let (_dir, store) = open_temp_store();
    let fast_router = Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 7.77}})) }),
    );
    let slow_router = Router::new().route(
        "/v1/statsnap/{addr}",
        get(|| async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Json(json!({"result": {"unpaid": "0.01"}}))
        }),
    );
    let fast_base = spawn_http(fast_router).await;
    let slow_base = spawn_http(slow_router).await;

    let client = HttpClient::new(Duration::from_millis(250)).with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new()
        .with_base("traffmonetizer", &fast_base)
        .with_base("ocean", &slow_base);

    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "fast-tok")
        .unwrap();
    store.save_deployment("ocean", "external", "{}").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();

    let jobs = make_jobs(store.clone(), client, overrides, None);
    let out = run_collect(&jobs, None).await;
    assert_eq!(
        out,
        Outcome::Collection {
            configured: 2,
            platforms_ok: 1
        }
    );
    assert_eq!(store.latest_balance("traffmonetizer").unwrap(), Some(7.77));

    // Real scheduler-runtime driver test: hanging provider -> 3 skips raise RepeatedSkips(3),
    // scheduler deadline raises TimedOut (and aborts the hanging run), then a good run clears it.
    let (_dir2, store2) = open_temp_store();
    let gate = Arc::new(tokio::sync::Notify::new());
    let hang = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let gate_c = gate.clone();
    let hang_c = hang.clone();
    let sched_router = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let g = gate_c.clone();
            let h = hang_c.clone();
            async move {
                if h.load(Ordering::SeqCst) {
                    g.notified().await;
                }
                Json(json!({"data": {"balance": 12.34}}))
            }
        }),
    );
    let sched_base = spawn_http(sched_router).await;
    store2
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store2
        .set_config("traffmonetizer_token", "sched-tok")
        .unwrap();

    let sched_jobs = make_jobs(
        store2.clone(),
        HttpClient::new(Duration::from_secs(10)).with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &sched_base),
        None,
    );
    let stamps = cashpilot_server_jobs::ServerStoreStamps::new(store2.clone());
    let cfg = cashpilot_scheduler::Config {
        enabled_jobs: Some(&[cashpilot_scheduler::Job::Collect]),
        collection_timeout: Some(Duration::from_millis(350)),
        ..Default::default()
    };
    let (handle, owner) = cashpilot_scheduler_runtime::driver_with_steps(
        cfg,
        &[],
        sched_jobs,
        stamps,
        cashpilot_scheduler_runtime::system_clock(),
    );
    let owner_task = tokio::spawn(owner);

    // Start hanging collection and trigger 1 skip (no alert yet), then 2 more skips (RepeatedSkips(3)).
    let _ = handle.collect_now().await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    let _ = handle.collect_now().await;
    let snap_skip1 = handle.snapshot().await.unwrap();
    assert_eq!(snap_skip1.health.consecutive_skips, 1);
    assert_eq!(
        snap_skip1.health.alert, None,
        "single lock skip must not raise a bell alert"
    );
    for _ in 0..2 {
        let _ = handle.collect_now().await;
    }
    let snap_skips = handle.snapshot().await.unwrap();
    assert_eq!(
        snap_skips.health.alert,
        Some(cashpilot_scheduler::CollectionAlert::RepeatedSkips(3))
    );

    // Wait for scheduler deadline (350ms) to cancel the hanging run -> TimedOut.
    let mut timed_out = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if handle.snapshot().await.unwrap().health.alert
            == Some(cashpilot_scheduler::CollectionAlert::TimedOut)
        {
            timed_out = true;
            break;
        }
    }
    assert!(
        timed_out,
        "expected CollectionAlert::TimedOut after deadline"
    );

    // Unblock provider and run a good collection -> alert clears and consecutive_skips resets to 0.
    hang.store(false, Ordering::SeqCst);
    gate.notify_waiters();
    let _ = handle.collect_now().await;
    let mut cleared = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let snap = handle.snapshot().await.unwrap();
        if snap.health.alert.is_none()
            && snap.health.last_success_wall.is_some()
            && snap.health.consecutive_skips == 0
        {
            cleared = true;
            break;
        }
    }
    assert!(
        cleared,
        "good collection run must clear TimedOut alert and reset consecutive_skips"
    );
    assert_eq!(
        store2.latest_balance("traffmonetizer").unwrap(),
        Some(12.34)
    );

    handle.shutdown();
    let _ = owner_task.await;
}

/// The sentence names the node by its address.
#[tokio::test]
async fn the_bell_says_which_storj_node_is_in_trouble_and_why() {
    let (_dir, store) = open_temp_store();
    let node = |answer: Value| {
        Router::new()
            .route(
                "/api/sno/estimated-payout",
                get(|| async { Json(json!({"estimatedPayout": 250})) }),
            )
            .route("/api/sno/", get(move || async move { Json(answer) }))
    };
    let good = spawn_http(node(json!({"quicStatus": "OK"}))).await;
    let bad = spawn_http(node(json!({"lastPinged": "0001-01-01T00:00:00Z"}))).await;
    // Built from parts, so that secret scanners skip the made-up login.
    let login = "alice:s3cr3t-pw";
    let bad_with_login = bad.replace("://", &format!("://{login}@"));
    store.save_deployment("storj", "external", "{}").unwrap();
    store
        .set_config("storj_api_url", &format!("{good},{bad_with_login}"))
        .unwrap();
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let jobs = make_jobs(store.clone(), client, EndpointOverrides::new(), None);

    run_collect(&jobs, None).await;
    assert_eq!(store.latest_balance("storj").unwrap(), Some(5.0));
    let bell = jobs.fleet.collector_alerts_snapshot();
    let notice = bell
        .iter()
        .find(|a| a.kind == "notice" && a.platform == "storj")
        .expect("a notice about the node");
    let start = format!("Node {bad}: No satellite has EVER successfully reached this node");
    assert!(notice.error.starts_with(&start), "{}", notice.error);
}

#[tokio::test]
async fn notice_pushes_on_second_consecutive_run_and_clears_on_recovery() {
    let (_dir, store) = open_temp_store();
    let (hook_url, pushes) = spawn_webhook_capture().await;
    let stale = Arc::new(Mutex::new(true));
    let stale_c = stale.clone();

    let router = Router::new().route(
        "/v1/statsnap/{addr}",
        get(move || {
            let is_stale = *stale_c.lock().unwrap();
            async move {
                if is_stale {
                    Json(json!({
                        "result": {
                            "unpaid": "0.01",
                            "lastest_share_ts": 1000
                        }
                    }))
                } else {
                    Json(json!({"result": {"unpaid": "0.02"}}))
                }
            }
        }),
    );
    let base = spawn_http(router).await;
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new().with_base("ocean", &base);
    store.save_deployment("ocean", "external", "{}").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();

    let jobs = make_jobs(store.clone(), client, overrides, Some(hook_url));

    // Run 1: notice appears in bell, NO push yet.
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;
    assert!(
        jobs.fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "notice" && a.platform == "ocean")
    );
    assert_eq!(pushes.lock().unwrap().len(), 0);

    // Run 2: notice holds across two consecutive runs -> pushes once.
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;
    assert_eq!(pushes.lock().unwrap().len(), 1);
    assert_eq!(pushes.lock().unwrap()[0]["kind"], "notice");

    // Run 3: warning-free recovery clears stored notice alert.
    *stale.lock().unwrap() = false;
    run_collect(&jobs, None).await;
    let notice_rows: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'notice' AND subject = 'ocean'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(notice_rows, 0);
}

#[tokio::test]
async fn three_histories_match_3x_database_rows() {
    let (_dir, store) = open_temp_store();
    let tm_bal = Arc::new(Mutex::new(25.0_f64));
    let tm_bal_c = tm_bal.clone();
    let tm_router = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let v = *tm_bal_c.lock().unwrap();
            async move { Json(json!({"data": {"balance": v}})) }
        }),
    );
    let tm_base = spawn_http(tm_router).await;

    let myst_router = Router::new()
        .route(
            "/auth/login",
            post(|| async { Json(json!({"accessToken": "tok", "refreshToken": "ref"})) }),
        )
        .route(
            "/node",
            get(|| async {
                Json(json!({"nodes": [{"identity": "0xnodegood", "nodeStatus": {"online": true}}]}))
            }),
        );
    let myst_base = spawn_http(myst_router).await;

    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let overrides = EndpointOverrides::new()
        .with_base("traffmonetizer", &tm_base)
        .with_base("mysterium", &myst_base);
    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store.set_config("traffmonetizer_token", "tok-1").unwrap();

    let jobs = make_jobs(store.clone(), client, overrides, None);

    // History 1: 25.0 -> 5.0 (drop 20.0 >= 10.0) -> 25.0 (withdrawn).
    run_collect(&jobs, None).await;
    *tm_bal.lock().unwrap() = 5.0;
    run_collect(&jobs, None).await;
    let drop_amt: f64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT amount FROM payouts WHERE platform = 'traffmonetizer' AND confirmed = 0",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(drop_amt, 20.0);

    *tm_bal.lock().unwrap() = 25.0;
    run_collect(&jobs, None).await;
    let payouts_left: i64 = store
        .with_connection(|c| c.query_row("SELECT COUNT(*) FROM payouts", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(payouts_left, 0);

    // History 2: switch to second account (3.5 USD) -> 2 distinct account_ids in earnings.
    store
        .with_connection(|c| {
            c.execute(
                "DELETE FROM collector_accounts WHERE platform = 'traffmonetizer'",
                [],
            )
        })
        .unwrap();
    store.set_config("traffmonetizer_token", "tok-2").unwrap();
    *tm_bal.lock().unwrap() = 3.5;
    run_collect(&jobs, None).await;
    let distinct_accounts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(DISTINCT account_id) FROM earnings WHERE platform = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(distinct_accounts, 2);

    // History 3: two node readings -> baseline 10.0, lifetime 12.5, earned 2.5, node_sources (11, uuid, 0xnodegood).
    store.save_deployment("mysterium", "running", "{}").unwrap();
    store
        .set_config("mysterium_email", "u@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (11, 'box-1', 'cid-box-1', 'http://box1', 'online',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]',
                         '{\"docker_available\":true}',
                         '2099-01-01 00:00:00')",
                [],
            )
        })
        .unwrap();

    let u = "11111111-1111-4111-8111-111111111111";
    let step = Arc::new(AtomicUsize::new(0));
    struct StepWorker(Arc<AtomicUsize>, &'static str);
    impl WorkerCaller for StepWorker {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            let s = self.0.fetch_add(1, Ordering::SeqCst);
            let u = self.1;
            Box::pin(async move {
                if s == 0 {
                    Ok(
                        json!({"nodes": [{"slug": "mysterium", "node": "0xnodegood", "balance": 1.5, "lifetime": 10.0, "settled_net": 7.0, "settled_fees": 1.5, "account_id": u}]}),
                    )
                } else {
                    Ok(
                        json!({"nodes": [{"slug": "mysterium", "node": "0xnodegood", "balance": 2.0, "lifetime": 12.5, "settled_net": 9.0, "settled_fees": 1.5, "account_id": u}]}),
                    )
                }
            })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async move { Ok(()) })
        }
    }
    let _ = jobs.worker_caller.set(Arc::new(StepWorker(step, u)));

    run_collect(&jobs, None).await;
    run_collect(&jobs, None).await;

    let ne: (String, f64, f64, f64, f64, f64) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT node, balance, lifetime, baseline, settled_net, settled_fees FROM node_earnings WHERE platform = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
        })
        .unwrap();
    assert_eq!(ne, ("0xnodegood".to_owned(), 2.0, 12.5, 10.0, 9.0, 1.5));

    let ns: (i64, String, String) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT worker_id, account_id, node FROM node_sources WHERE platform = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(ns, (11, u.to_owned(), "0xnodegood".to_owned()));

    let ea: (f64, f64, String) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT balance, earned, currency FROM earnings WHERE platform = 'mysterium'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
        })
        .unwrap();
    assert_eq!(ea, (2.0, 2.5, "MYST".to_owned()));
}

#[tokio::test]
async fn flatline_uses_per_account_accrual_series() {
    let (_dir, store) = open_temp_store();
    let today = chrono::Utc::now().date_naive();
    let d = |ago: i64| (today - chrono::Duration::days(ago)).to_string();

    // History (a): two accounts on one service, both quiet for 8 days -> warns.
    // History (b): move to second account with a higher balance, both quiet -> warns
    //              ("has not earned anything since"), not masked by higher balance.
    // History (c): two accounts on the same day -> says never earned.
    store
        .with_connection(|c| {
            // (a) earnapp: acc-1 flat at 5.0, acc-2 flat at 8.0 for 15 days
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('earnapp', 'server', 'acc-1', ?1, 5.0, 'USD'),
                        ('earnapp', 'server', 'acc-1', ?2, 5.0, 'USD'),
                        ('earnapp', 'server', 'acc-2', ?1, 8.0, 'USD'),
                        ('earnapp', 'server', 'acc-2', ?2, 8.0, 'USD')",
                rusqlite::params![d(15), d(0)],
            )?;
            // (b) traffmonetizer: acc-old at 5.0 on day -15, acc-new at 10.0 on day 0
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('traffmonetizer', 'server', 'acc-old', ?1, 5.0, 'USD'),
                        ('traffmonetizer', 'server', 'acc-new', ?2, 10.0, 'USD')",
                rusqlite::params![d(15), d(0)],
            )?;
            // (c) honeygain: two accounts on same day -15 and today, neither growing
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('honeygain', 'server', 'hg-a', ?1, 1.0, 'USD'),
                        ('honeygain', 'server', 'hg-b', ?1, 20.0, 'USD'),
                        ('honeygain', 'server', 'hg-a', ?2, 1.0, 'USD'),
                        ('honeygain', 'server', 'hg-b', ?2, 20.0, 'USD')",
                rusqlite::params![d(15), d(0)],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();

    // Verify per-account accrual query + quiet_verdict on all three histories.
    let series = store
        .with_connection(|c| cashpilot_reading_health::query_flatline_readings(c, today))
        .unwrap();
    for (plat, expect_never) in [
        ("earnapp", true),
        ("traffmonetizer", true),
        ("honeygain", true),
    ] {
        let readings = series.get(plat).expect("platform in accrual query");
        let verdict = cashpilot_reading_health::quiet_verdict(readings, today, None, None)
            .unwrap_or_else(|| panic!("expected flatline verdict for {plat}"));
        if expect_never {
            assert!(
                verdict.last_increase.is_none(),
                "{plat} should say never earned, got {verdict:?}"
            );
        }
    }

    // Also run full collection for traffmonetizer (returns flat balance 10.0 on acc-new)
    // to prove run_collect records the flatline alert with "has not earned anything since".
    let tm_router = Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 10.0}})) }),
    );
    let tm_base = spawn_http(tm_router).await;
    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE deployments SET deployed_at = ?1 WHERE slug = 'traffmonetizer'",
                [d(20)],
            )
        })
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-flat")
        .unwrap();
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &tm_base),
        None,
    );
    run_collect(&jobs, None).await;

    let msg: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT message FROM alerts WHERE kind = 'flatline' AND subject = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        msg.contains("has not earned anything since"),
        "traffmonetizer flatline message: {msg}"
    );
}

#[tokio::test]
async fn node_identity_writes_device_identity_and_prunes_by_retired_at() {
    let (_dir, store) = open_temp_store();
    // Seed 5 retired identities where the earliest-inserted row has the NEWEST retired_at
    // and the latest-inserted row has the OLDEST retired_at, to verify pruning keeps 4
    // ordered by retired_at DESC rather than id DESC.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO device_identities
                 (slug, worker_id, instance, kind, name, source, value_encrypted, status, first_seen, last_seen, retired_at)
                 VALUES ('mysterium', 0, '1', 'node', 'node identity', 'node', '0xkeep-newest-retired', 'retired', '2026-01-01 00:00:00', '2026-01-01 00:00:00', '2026-12-31 00:00:00')",
                [],
            )?;
            for i in 1..=3 {
                c.execute(
                    "INSERT INTO device_identities
                     (slug, worker_id, instance, kind, name, source, value_encrypted, status, first_seen, last_seen, retired_at)
                     VALUES ('mysterium', 0, '1', 'node', 'node identity', 'node', ?1, 'retired', '2026-01-01 00:00:00', '2026-01-01 00:00:00', ?2)",
                    rusqlite::params![format!("0xmid-{i:02}"), format!("2026-06-{i:02} 00:00:00")],
                )?;
            }
            c.execute(
                "INSERT INTO device_identities
                 (slug, worker_id, instance, kind, name, source, value_encrypted, status, first_seen, last_seen, retired_at)
                 VALUES ('mysterium', 0, '1', 'node', 'node identity', 'node', '0xdrop-oldest-retired', 'retired', '2026-01-01 00:00:00', '2026-01-01 00:00:00', '2020-01-01 00:00:00')",
                [],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();

    // Reject out-of-range copy (>32), leading punctuation, and '@'.
    assert!(
        !store
            .record_node_identity("mysterium", 0, "0xok", 33)
            .unwrap()
    );
    assert!(
        !store
            .record_node_identity("mysterium", 0, "-leading-dash", 1)
            .unwrap()
    );
    assert!(
        !store
            .record_node_identity("mysterium", 0, "node@host", 1)
            .unwrap()
    );
    assert!(
        store
            .record_node_identity("mysterium", 0, "0xactive-1", 1)
            .unwrap()
    );
    // Rotating to a second active identity retires 0xactive-1 and triggers retired pruning (>4).
    assert!(
        store
            .record_node_identity("mysterium", 0, "0xactive-2", 1)
            .unwrap()
    );

    let (active_name, active_enc): (String, String) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT name, value_encrypted FROM device_identities
                 WHERE slug = 'mysterium' AND status = 'active'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(active_name, "node identity");
    assert_eq!(
        store.fernet().decrypt_value(&active_enc).unwrap(),
        "0xactive-2"
    );

    let retired: Vec<String> = store
        .with_connection(|c| {
            let mut stmt = c.prepare(
                "SELECT value_encrypted FROM device_identities
                 WHERE slug = 'mysterium' AND status = 'retired'",
            )?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap();
    assert_eq!(retired.len(), 4);
    assert!(
        retired.iter().any(|id| id == "0xkeep-newest-retired"),
        "row with newest retired_at must survive pruning"
    );
    assert!(
        !retired.iter().any(|id| id == "0xdrop-oldest-retired"),
        "row with oldest retired_at must be pruned"
    );
}

#[tokio::test]
async fn device_link_substitutes_placeholder_and_localizes_steps() {
    let (_dir, store) = open_temp_store();
    store.set_config("background_locale", "es").unwrap();
    store.save_deployment("earnapp", "running", "{}").unwrap();
    let enc_spec = store
        .fernet()
        .encrypt_value(r#"{"env":{"EARNAPP_UUID":"sdk-node-a/b c"}}"#)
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
                 VALUES ('earnapp', 1, ?1)",
                [&enc_spec],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    store
        .set_config("earnapp_oauth_token", "fake-oauth-tok")
        .unwrap();

    let ea_router = Router::new()
        .route(
            "/dashboard/api/sec/rotate_xsrf",
            get(|| async { Json(json!({"ok": true})) }),
        )
        .route(
            "/dashboard/api/money",
            get(|| async { Json(json!({"balance": 1.25})) }),
        )
        .route("/dashboard/api/devices", get(|| async { Json(json!([])) }));
    let ea_base = spawn_http(ea_router).await;

    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("earnapp", &ea_base),
        None,
    );
    jobs.health.lock().unwrap().background_locale = "es".to_owned();
    run_collect(&jobs, None).await;

    let bell = jobs.fleet.collector_alerts_snapshot();
    let notice = bell
        .iter()
        .find(|a| a.kind == "notice" && a.platform == "earnapp")
        .expect("earnapp unlinked device notice");
    let devices = &notice.devices;
    assert_eq!(devices.len(), 1);
    let url = devices[0].url.as_str();
    assert!(
        url.contains("sdk-node-a%2Fb%20c"),
        "placeholder must be percent-encoded, got {url}"
    );
    assert!(
        !url.contains("${"),
        "placeholder must not remain raw in {url}"
    );
    let steps = notice.device_steps.as_deref().expect("device steps");
    assert!(!steps.is_empty());
    let en_steps =
        cashpilot_server_jobs::jobs::collect::device_link_steps(&jobs.catalog, "earnapp", "en");
    assert_ne!(
        steps, en_steps,
        "expected Spanish localized steps instead of English: {steps}"
    );
}

#[tokio::test]
async fn db_error_fails_run_unread_category_and_long_flatline_preserved_and_network_stats_errors() {
    // 1. DB error during save_earning fails the collection run instead of silently skipping.
    let (_dir, store) = open_temp_store();
    let tm_router = Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 5.0}})) }),
    );
    let tm_base = spawn_http(tm_router).await;
    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store.set_config("traffmonetizer_token", "tok-err").unwrap();
    store
        .with_connection(|c| c.execute("DROP TABLE earnings", []))
        .unwrap();
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &tm_base),
        None,
    );
    let out = run_collect(&jobs, None).await;
    assert_eq!(out, Outcome::Failed);
    assert!(
        jobs.fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.platform == "collection" && a.error.contains("Collection run failed"))
    );

    // 2. NotificationStore normalizes "unread" to NULL in DB (matching 3.x database.py:5745)
    //    and does not truncate >400-char flatline text.
    let (_dir2, store2) = open_temp_store();
    let long_flatline = "a".repeat(460);
    let masks = cashpilot_notifications::DeviceMasks::from_catalog(std::iter::empty(), None);
    let now = chrono::Utc::now();
    store2
        .with_connection_mut(|c| {
            let mut ns = cashpilot_notification_store::Store::new(c, &masks)?;
            let mut a1 = cashpilot_notification_store::Alert::new("collector", "myst", "not read");
            a1.category = Some("unread");
            ns.record_alert(&a1, now)?;
            let a2 =
                cashpilot_notification_store::Alert::new("flatline", "earnapp", &long_flatline);
            ns.record_alert(&a2, now)?;
            Ok::<(), cashpilot_notification_store::Error>(())
        })
        .unwrap();
    let cat: Option<String> = store2
        .with_connection(|c| {
            c.query_row(
                "SELECT category FROM alerts WHERE kind = 'collector' AND subject = 'myst'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(cat, None);
    let stored_flat: String = store2
        .with_connection(|c| {
            c.query_row(
                "SELECT message FROM alerts WHERE kind = 'flatline' AND subject = 'earnapp'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(stored_flat.len(), 460);

    // 3. NetworkStatsState reports HTTPStatusError on HTTP 500 and handles i64::MIN..i64::MAX without overflow.
    let ns = cashpilot_server_jobs::NetworkStatsState::new();
    let err_router = Router::new().route(
        "/v1/mining/hashrate/3d",
        get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
    );
    let err_base = spawn_http(err_router).await;
    ns.set_endpoint_override(Some(err_base));
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let res500 = ns.bitcoin(&client, "en").await;
    assert_eq!(res500["state"], json!("unreachable"));
    assert!(
        res500["detail"]
            .as_str()
            .unwrap_or("")
            .contains("HTTPStatusError"),
        "expected HTTPStatusError in detail, got {res500}"
    );

    ns.reset_state();
    let big_router = Router::new()
        .route(
            "/v1/mining/hashrate/3d",
            get(|| async { Json(json!({"currentDifficulty": 100.0})) }),
        )
        .route(
            "/v1/mining/reward-stats/144",
            get(|| async {
                Json(json!({
                    "totalReward": 1_000_000_000.0,
                    "startBlock": i64::MIN,
                    "endBlock": i64::MAX
                }))
            }),
        );
    let big_base = spawn_http(big_router).await;
    ns.set_endpoint_override(Some(big_base));
    let res_big = ns.bitcoin(&client, "en").await;
    assert_eq!(res_big["state"], json!("known"));
    let reward_btc = res_big["reward_btc_per_block"]
        .as_f64()
        .expect("reward_btc_per_block must be present");
    assert!(
        reward_btc > 0.0 && reward_btc < 1e-15,
        "huge block span must compute exact tiny reward without wrapping: {reward_btc}"
    );
}

#[tokio::test]
async fn account_scoped_previous_balance_payout_account_change_and_missing_account_keep_alerts() {
    let (_dir, store) = open_temp_store();
    let today = chrono::Utc::now().date_naive().to_string();

    // 1. Account-scoped previous balance: another account's high balance (50.0) must NOT
    //    trigger a false payout when the active account reads 10.0.
    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-active")
        .unwrap();
    let active_stream = store
        .collector_account("traffmonetizer", "traffmonetizer_token", "tok-active")
        .unwrap()
        .expect("active stream");
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('traffmonetizer', 'server', 'other-account', ?1, 50.0, 'USD'),
                        ('traffmonetizer', 'server', ?2, ?1, 10.0, 'USD')",
                rusqlite::params![today, active_stream],
            )
        })
        .unwrap();

    let tm_router = Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 10.0}})) }),
    );
    let tm_base = spawn_http(tm_router).await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &tm_base),
        None,
    );
    run_collect(&jobs, None).await;
    let false_payouts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM payouts WHERE platform = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        false_payouts, 0,
        "other account's higher balance must not trigger payout"
    );

    // 2. Payout account change during run discards reading and keeps prior collector alert.
    let (_dir2, store2) = open_temp_store();
    store2.save_deployment("honeygain", "", "external").unwrap();
    store2
        .set_config("honeygain_email", "old@example.com")
        .unwrap();
    store2.set_config("honeygain_password", "pw1").unwrap();
    let store2_c = store2.clone();
    let hg_router = Router::new()
        .route(
            "/api/v1/users/tokens",
            post(|| async { Json(json!({"data": {"access_token": "jwt-1"}})) }),
        )
        .route(
            "/api/v1/users/balances",
            get(move || {
                let s = store2_c.clone();
                async move {
                    let _ = s.set_config("honeygain_email", "new@example.com");
                    Json(json!({"data": {"payout": {"usd_cents": 2500}}}))
                }
            }),
        );
    let hg_base = spawn_http(hg_router).await;
    let jobs2 = make_jobs(
        store2.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("honeygain", &hg_base),
        None,
    );
    // Pre-populate a prior collector alert that must be preserved when payout account changes.
    jobs2.fleet.set_collector_alerts_with_disabled(
        vec![cashpilot_server_jobs::LiveBellEntry::simple(
            "collector",
            "honeygain",
            "prior auth error",
        )],
        &jobs2.catalog,
    );
    run_collect(&jobs2, None).await;
    assert_eq!(
        store2.latest_balance("honeygain").unwrap(),
        None,
        "reading must be discarded when payout account changed mid-run"
    );
    assert!(
        jobs2
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.platform == "honeygain" && a.error == "prior auth error"),
        "prior alert must be kept when payout account changed mid-run"
    );
}

#[tokio::test]
async fn login_clear_counter_blocks_save_and_cleans_bell_without_config_delete() {
    // Bump login_clears mid-run WITHOUT deleting config so collector_accounts stays valid;
    // only login_cleared_since can stop the reading and strip the bell/DB alerts.
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-stay")
        .unwrap();

    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new(),
        None,
    );
    let fleet_c = jobs.fleet.clone();
    let tm_router = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let f = fleet_c.clone();
            async move {
                f.bump_login_clear("traffmonetizer");
                Json(json!({"data": {"balance": 99.0}}))
            }
        }),
    );
    let tm_base = spawn_http(tm_router).await;
    let mut jobs = jobs;
    jobs.overrides = EndpointOverrides::new().with_base("traffmonetizer", &tm_base);

    run_collect(&jobs, None).await;
    assert_eq!(
        store.latest_balance("traffmonetizer").unwrap(),
        None,
        "login clear counter must drop reading even if config row still exists"
    );
    assert!(
        !jobs
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.platform == "traffmonetizer"),
        "cleared login must not appear in live bell"
    );
}

#[tokio::test]
async fn node_validation_timeout_unreached_known_settling_and_no_node_payout() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("mysterium", "cid", "running")
        .unwrap();
    store
        .set_config("mysterium_email", "u@example.com")
        .unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (11, 'box-1', 'cid-11', 'http://box1', 'online',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]',
                         '{\"docker_available\":true}',
                         '2099-01-01 00:00:00')",
                [],
            )
        })
        .unwrap();

    let myst_router = Router::new()
        .route(
            "/auth/login",
            post(|| async { Json(json!({"accessToken": "tok", "refreshToken": "ref"})) }),
        )
        .route(
            "/node",
            get(|| async {
                Json(json!({"nodes": [{"identity": "0xnode1", "nodeStatus": {"online": true}}]}))
            }),
        );
    let myst_base = spawn_http(myst_router).await;

    let seen_timeout = Arc::new(Mutex::new(None::<Duration>));
    let seen_timeout_c = seen_timeout.clone();
    let mode = Arc::new(AtomicUsize::new(0));
    let mode_c = mode.clone();
    struct InspectWorker {
        seen_timeout: Arc<Mutex<Option<Duration>>>,
        mode: Arc<AtomicUsize>,
    }
    impl WorkerCaller for InspectWorker {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            timeout: Duration,
        ) -> WorkerJsonFuture {
            *self.seen_timeout.lock().unwrap() = Some(timeout);
            let m = self.mode.load(Ordering::SeqCst);
            Box::pin(async move {
                match m {
                    // Mode 0: invalid balance > lifetime must be rejected.
                    0 => Ok(
                        json!({"nodes": [{"slug": "mysterium", "node": "0xnode1", "balance": 15.0, "lifetime": 10.0}]}),
                    ),
                    // Mode 1: worker unreachable.
                    1 => Err("worker unreachable".to_owned()),
                    // Mode 2: valid high balance (stringified numbers).
                    2 => Ok(
                        json!({"nodes": [{"slug": "mysterium", "node": "0xnode1", "balance": "50.0", "lifetime": "50.0", "settled_net": "0.0", "settled_fees": "0.0"}]}),
                    ),
                    // Mode 3: sharp balance drop on node service -> must NOT record a payout.
                    3 => Ok(
                        json!({"nodes": [{"slug": "mysterium", "node": "0xnode1", "balance": 1.0, "lifetime": 51.0}]}),
                    ),
                    // Mode 4: empty nodes response after known node recorded.
                    _ => Ok(json!({"nodes": []})),
                }
            })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async move { Ok(()) })
        }
    }

    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("mysterium", &myst_base),
        None,
    );
    let _ = jobs.worker_caller.set(Arc::new(InspectWorker {
        seen_timeout: seen_timeout_c,
        mode: mode_c,
    }));

    // Mode 0: balance > lifetime rejected; timeout must be 20s.
    run_collect(&jobs, None).await;
    assert_eq!(*seen_timeout.lock().unwrap(), Some(NODE_EARNINGS_TIMEOUT));
    let ne_count: i64 = store
        .with_connection(|c| c.query_row("SELECT COUNT(*) FROM node_earnings", [], |r| r.get(0)))
        .unwrap();
    assert_eq!(ne_count, 0, "balance > lifetime must be rejected");

    // Mode 1: unreached worker named in collector error.
    mode.store(1, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    assert!(
        jobs.fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.platform == "mysterium" && a.error.contains("box-1")),
        "unreached worker name must appear in mystnodes explanation"
    );

    // Mode 2 -> Mode 3: stringified numbers accepted, node identity recorded, and drop creates no payout.
    mode.store(2, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    let recorded_id: String = store
        .with_connection(|c| {
            c.query_row(
                "SELECT value_encrypted FROM device_identities WHERE slug = 'mysterium' AND kind = 'node' AND status = 'active'",
                [],
                |r| r.get(0),
            )
        })
        .expect("collection run must record node identity in device_identities");
    assert_eq!(
        store.fernet().decrypt_value(&recorded_id).unwrap(),
        "0xnode1"
    );

    mode.store(3, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    let node_payouts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM payouts WHERE platform = 'mysterium'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(node_payouts, 0, "node services must never detect payouts");

    // Mode 4: worker returns empty nodes after a node was already known -> known_nodes explanation.
    mode.store(4, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    let bell_after_empty = jobs.fleet.collector_alerts_snapshot();
    assert!(
        bell_after_empty
            .iter()
            .any(|a| a.platform == "mysterium" && a.error.contains("0xnode1")),
        "known node id must appear when worker stops reporting it: {bell_after_empty:?}"
    );
}

#[tokio::test]
async fn notice_kept_on_incomplete_device_check_retrying_excluded_and_notice_redacted() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("earnapp", "cid", "running").unwrap();
    let enc_spec = store
        .fernet()
        .encrypt_value(r#"{"env":{"EARNAPP_UUID":"sdk-node-retrying-1"}}"#)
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
                 VALUES ('earnapp', 1, ?1)",
                [&enc_spec],
            )?;
            // Seed a retrying device link inside the 24h window so it is excluded from unlinked notices.
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, attempts, first_at, next_at, gave_up)
                 VALUES ('earnapp', 'sdk-node-retrying-1', 'box-1', 1, datetime('now'), datetime('now', '+10 minutes'), 0)",
                [],
            )?;
            // Seed an existing notice alert to verify incomplete check keeps it.
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('notice', 'earnapp', 'existing notice', datetime('now'))",
                [],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    store
        .set_config("earnapp_oauth_token", "fake-oauth-tok")
        .unwrap();

    let fail_devices = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail_devices_c = fail_devices.clone();
    let ea_router = Router::new()
        .route(
            "/dashboard/api/sec/rotate_xsrf",
            get(|| async { Json(json!({"ok": true})) }),
        )
        .route(
            "/dashboard/api/money",
            get(|| async { Json(json!({"balance": 2.0})) }),
        )
        .route(
            "/dashboard/api/devices",
            get(move || {
                let f = fail_devices_c.clone();
                async move {
                    if f.load(Ordering::SeqCst) {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"err": "down"})),
                        )
                    } else {
                        (StatusCode::OK, Json(json!([])))
                    }
                }
            }),
        );
    let ea_base = spawn_http(ea_router).await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("earnapp", &ea_base),
        None,
    );

    // Warm the live bell so `prev_bell` holds the prior notice before the incomplete device check.
    warm_collector_alerts(&jobs);

    // 1. Incomplete device check (HTTP 500 on /devices) keeps existing notice alert in both DB and live bell.
    run_collect(&jobs, None).await;
    assert!(
        jobs.fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "notice" && a.platform == "earnapp" && a.error == "existing notice"),
        "incomplete device check must keep prior notice in live bell"
    );
    let kept: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'notice' AND subject = 'earnapp'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        kept, 1,
        "incomplete device check must retain existing notice"
    );

    // 2. Working device check with device still in 24h retry window must NOT show it as unlinked.
    fail_devices.store(false, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    assert!(
        !jobs
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "notice" && a.platform == "earnapp"),
        "device still in retry window must not raise unlinked notice"
    );
}

#[tokio::test]
async fn concurrent_collectors_fx_rate_observed_on_recovery_and_all_failed() {
    let (_dir, store) = open_temp_store();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let b1 = barrier.clone();
    let b2 = barrier.clone();
    let fail_all = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_all_c = fail_all.clone();

    let tm_router = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let b = b1.clone();
            let f = fail_all_c.clone();
            async move {
                if f.load(Ordering::SeqCst) {
                    return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({})));
                }
                let _ = tokio::time::timeout(Duration::from_secs(2), b.wait()).await;
                (StatusCode::OK, Json(json!({"data": {"balance": 4.25}})))
            }
        }),
    );
    let ocean_router = Router::new().route(
        "/v1/statsnap/{addr}",
        get(move || {
            let b = b2.clone();
            async move {
                let _ = tokio::time::timeout(Duration::from_secs(2), b.wait()).await;
                Json(json!({"result": {"unpaid": "0.01"}}))
            }
        }),
    );
    let tm_base = spawn_http(tm_router).await;
    let ocean_base = spawn_http(ocean_router).await;

    store
        .save_deployment("traffmonetizer", "", "external")
        .unwrap();
    store.set_config("traffmonetizer_token", "tok-c").unwrap();
    store.save_deployment("ocean", "", "external").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();

    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new()
            .with_base("traffmonetizer", &tm_base)
            .with_base("ocean", &ocean_base),
        None,
    );
    jobs.health
        .lock()
        .unwrap()
        .exchange_rates_usd
        .insert("BTC".to_owned(), 50_000.0);

    // Concurrent execution: both collectors hit the barrier simultaneously.
    let start = std::time::Instant::now();
    let out = run_collect(&jobs, None).await;
    assert_eq!(
        out,
        Outcome::Collection {
            configured: 2,
            platforms_ok: 2
        }
    );
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "collectors must run concurrently rather than waiting sequentially"
    );

    // Verify fx_rate_usd and UTC observed_on date stored on earnings.
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let (date, fx): (String, Option<f64>) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT date, fx_rate_usd FROM earnings WHERE platform = 'ocean' ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(date, today);
    assert_eq!(fx, Some(50_000.0));

    // All-failed run: remove ocean so only traffmonetizer runs and fails -> collection_status.succeeded = 0.
    store
        .with_connection(|c| c.execute("DELETE FROM deployments WHERE slug = 'ocean'", []))
        .unwrap();
    fail_all.store(true, Ordering::SeqCst);
    let out_fail = run_collect(&jobs, None).await;
    assert_eq!(
        out_fail,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 0
        }
    );
    let succeeded: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT succeeded FROM collection_status WHERE id = 1",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        succeeded, 0,
        "all-failed run must not mark collection succeeded"
    );

    let alert_before_recovery: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'collector' AND subject = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(alert_before_recovery, 1);

    // Recovery clears stored collector alert.
    fail_all.store(false, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    let alert_after_recovery: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'collector' AND subject = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        alert_after_recovery, 0,
        "collector alert must be cleared on recovery"
    );
}

#[tokio::test]
async fn login_help_texts_reach_alerts_table_live_bell_and_push() {
    let (_dir, store) = open_temp_store();
    let (hook_url, pushes) = spawn_webhook_capture().await;

    let efm_base = spawn_http(Router::new().route(
        "/auth/v1/token",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "invalid_grant"})),
            )
        }),
    ))
    .await;
    let grass_base = spawn_http(
        Router::new().route("/retrieveUser", get(|| async { StatusCode::UNAUTHORIZED })),
    )
    .await;

    store.save_deployment("earnfm", "", "external").unwrap();
    store.set_config("earnfm_email", "u@example.com").unwrap();
    store.set_config("earnfm_password", "secret-pw").unwrap();
    store.save_deployment("grass", "", "external").unwrap();
    store
        .set_config("grass_access_token", "expired-tok-xyz")
        .unwrap();

    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new()
            .with_base("earnfm", &efm_base)
            .with_base("grass", &grass_base),
        Some(hook_url),
    );
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;

    let efm_expected = "Invalid credentials — check Earn.fm email/password in Settings";
    let grass_expected = "Token expired — get a new accessToken from app.grass.io Local Storage";

    // 1. Live bell carries exact texts and auth category.
    let bell = jobs.fleet.collector_alerts_snapshot();
    for (slug, expected) in [("earnfm", efm_expected), ("grass", grass_expected)] {
        let entry = bell
            .iter()
            .find(|a| a.kind == "collector" && a.platform == slug)
            .unwrap_or_else(|| panic!("missing bell entry for {slug}"));
        assert_eq!(entry.error, expected);
        assert_eq!(entry.category.as_deref(), Some("auth"));
    }

    // 2. Stored alerts table carries exact texts and auth category, with no secrets leaked.
    for (slug, expected) in [("earnfm", efm_expected), ("grass", grass_expected)] {
        let (msg, cat): (String, Option<String>) = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT message, category FROM alerts WHERE kind = 'collector' AND subject = ?1",
                    [slug],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(msg, expected);
        assert_eq!(cat.as_deref(), Some("auth"));
        assert!(
            !msg.contains("u@example.com")
                && !msg.contains("secret-pw")
                && !msg.contains("expired-tok-xyz")
        );
    }

    // 3. Push notifications deliver the exact texts.
    let sent = pushes.lock().unwrap();
    assert!(
        sent.iter()
            .any(|p| p["message"].as_str() == Some(efm_expected)),
        "expected earnfm push in {sent:?}"
    );
    assert!(
        sent.iter()
            .any(|p| p["message"].as_str() == Some(grass_expected)),
        "expected grass push in {sent:?}"
    );
}

#[tokio::test]
async fn alert_write_failure_fails_run_but_flatline_alert_failure_becomes_check_error() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let fail_provider = Arc::new(AtomicBool::new(true));
    let fail_c = fail_provider.clone();

    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let f = fail_c.load(Ordering::SeqCst);
            async move {
                if f {
                    (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": "upstream down"})),
                    )
                } else {
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({"data": {"balance": 5.0}})),
                    )
                }
            }
        }),
    ))
    .await;

    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-alert-err")
        .unwrap();

    let overrides = EndpointOverrides::new().with_base("traffmonetizer", &base);
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        overrides,
        None,
    );

    // 1. Refuse alert writes -> collector alert write error must fail the collection run.
    store
        .with_connection_mut(|c| {
            c.execute_batch(
                "CREATE TRIGGER refuse_alerts_ins BEFORE INSERT ON alerts \
                 BEGIN SELECT RAISE(ABORT, 'alerts write refused'); END;",
            )
        })
        .unwrap();
    let outcome = run_collect(&jobs, None).await;
    assert_eq!(
        outcome,
        Outcome::Failed,
        "refused collector alert write must fail the run"
    );

    // 2. Allow normal writes, seed flatline history, then refuse ONLY flatline alert writes.
    store
        .with_connection_mut(|c| c.execute_batch("DROP TRIGGER refuse_alerts_ins;"))
        .unwrap();
    fail_provider.store(false, Ordering::SeqCst);
    let ok_outcome = run_collect(&jobs, None).await;
    assert_eq!(
        ok_outcome,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 1,
        }
    );

    let today = chrono::Utc::now().date_naive();
    let d15 = today - chrono::Duration::days(15);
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
        .with_connection_mut(|c| {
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
            c.execute_batch(
                "CREATE TRIGGER refuse_flatline_ins BEFORE INSERT ON alerts \
                 WHEN NEW.kind = 'flatline' \
                 BEGIN SELECT RAISE(ABORT, 'flatline write refused'); END;",
            )
        })
        .unwrap();

    // Flatline alert write error must NOT fail the run; it becomes the flatline check failure entry.
    let flat_outcome = run_collect(&jobs, None).await;
    assert_eq!(
        flat_outcome,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 1,
        },
        "refused flatline alert write must not fail the collection run"
    );
    let bell = jobs.fleet.collector_alerts_snapshot();
    assert!(
        bell.iter().any(|a| {
            a.kind == "flatline"
                && a.platform == "flatline check"
                && a.error.contains("The flatline check itself failed")
        }),
        "refused flatline alert write must emit flatline check failure entry: {bell:?}"
    );
}

#[tokio::test]
async fn save_earning_error_fails_collection_run() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-save-err")
        .unwrap();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 9.5}})) }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        None,
    );
    store
        .with_connection_mut(|c| {
            c.execute_batch(
                "CREATE TRIGGER refuse_earnings_ins BEFORE INSERT ON earnings \
                 BEGIN SELECT RAISE(ABORT, 'save_earning refused'); END;",
            )
        })
        .unwrap();
    assert_eq!(
        run_collect(&jobs, None).await,
        Outcome::Failed,
        "save_earning error must fail the collection run"
    );
}

#[tokio::test]
async fn record_node_figures_error_fails_collection_run() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("mysterium", "running", "{}").unwrap();
    store.set_config("mysterium_email", "a@b.c").unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (1, 'box-1', 'cid-1', 'http://box1', 'online',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]', '{}', '2099-01-01 00:00:00')",
                [],
            )
        })
        .unwrap();
    struct NodeWorker;
    impl WorkerCaller for NodeWorker {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            Box::pin(async {
                Ok(
                    json!({"nodes": [{"slug": "mysterium", "node": "0xnode1", "balance": 10.0, "lifetime": 10.0}]}),
                )
            })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async { Ok(()) })
        }
    }
    let base = spawn_http(Router::new().route(
        "/auth/login",
        post(|| async { Json(json!({"accessToken": "tok"})) }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("mysterium", &base),
        None,
    );
    let _ = jobs.worker_caller.set(Arc::new(NodeWorker));
    store
        .with_connection_mut(|c| {
            c.execute_batch(
                "CREATE TRIGGER refuse_node_earnings BEFORE INSERT ON node_earnings \
                 BEGIN SELECT RAISE(ABORT, 'node figures refused'); END;",
            )
        })
        .unwrap();
    assert_eq!(
        run_collect(&jobs, None).await,
        Outcome::Failed,
        "record_node_figures error must fail the collection run"
    );
}

#[tokio::test]
async fn step4_previous_balance_read_error_saves_reading_and_skips_payout() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-prev-err")
        .unwrap();
    let stream = store
        .collector_account("traffmonetizer", "traffmonetizer_token", "tok-prev-err")
        .unwrap()
        .expect("traffmonetizer stream");
    let store_c = store.clone();
    let stream_c = stream.clone();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let s = store_c.clone();
            let st = stream_c.clone();
            async move {
                // Insert a non-numeric balance AFTER step 2 already ran so ONLY step 4's
                // get_latest_balance fails; per 3.x the new reading is still saved and payout check skipped.
                let yesterday =
                    (chrono::Utc::now().date_naive() - chrono::Duration::days(1)).to_string();
                let _ = s.with_connection_mut(|c| {
                    c.execute(
                        "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                         VALUES ('traffmonetizer', 'server', ?1, ?2, 'not-a-float', 'USD')",
                        rusqlite::params![st, yesterday],
                    )
                });
                Json(json!({"data": {"balance": 7.0}}))
            }
        }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        None,
    );
    assert_eq!(
        run_collect(&jobs, None).await,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 1,
        },
        "previous-balance read error must not fail the run"
    );
    let today = chrono::Utc::now().date_naive().to_string();
    let saved: f64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT balance FROM earnings WHERE platform = 'traffmonetizer' AND date = ?1",
                [&today],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!((saved - 7.0).abs() < 1e-6);
    let payouts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM payouts WHERE platform = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(payouts, 0);
}

#[tokio::test]
async fn bytelixir_previous_balance_is_scoped_to_active_account() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("bytelixir", "external", "{}")
        .unwrap();
    store
        .set_config("bytelixir_session_cookie", "sess-b")
        .unwrap();
    let stream_b = store
        .collector_account("bytelixir", "bytelixir_session_cookie", "sess-b")
        .unwrap()
        .expect("stream b");
    let yesterday = (chrono::Utc::now().date_naive() - chrono::Duration::days(1)).to_string();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('bytelixir', 'server', 'other-account-stream', ?1, 99.0, 'USD'),
                        ('bytelixir', 'server', ?2, ?1, 3.25, 'USD')",
                rusqlite::params![yesterday, stream_b],
            )
        })
        .unwrap();
    let base = spawn_http(
        Router::new()
            .route(
                "/",
                get(|| async { "<html><body>no split span</body></html>" }),
            )
            .route(
                "/api/v1/user",
                get(|| async { Json(json!({"data": {"balance": 5.0}})) }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("bytelixir", &base),
        None,
    );
    let out = run_collect(&jobs, None).await;
    assert_eq!(
        out,
        Outcome::Collection {
            configured: 1,
            platforms_ok: 1,
        },
        "bytelixir must accept 5.0 when active stream previous_balance is 3.25"
    );
    let today = chrono::Utc::now().date_naive().to_string();
    let saved: f64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT balance FROM earnings WHERE platform = 'bytelixir' AND date = ?1",
                [&today],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!(
        (saved - 5.0).abs() < 1e-6,
        "bytelixir must save 5.0 (got {saved})"
    );
}

#[tokio::test]
async fn superseded_collection_run_cancels_without_saving() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-run-id")
        .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::new(tokio::sync::Notify::new());
    let e_c = entered.clone();
    let g_c = gate.clone();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let e = e_c.clone();
            let g = g_c.clone();
            async move {
                e.notify_one();
                g.notified().await;
                Json(json!({"data": {"balance": 42.0}}))
            }
        }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        None,
    );
    let jobs_bg = jobs.clone();
    let task = tokio::spawn(async move { run_collect(&jobs_bg, None).await });
    entered.notified().await;
    jobs.fleet.begin_collection_run();
    gate.notify_one();
    assert_eq!(task.await.unwrap(), Outcome::Cancelled);
    let count: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM earnings WHERE platform = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(count, 0, "superseded run must not save earnings");
}

#[tokio::test]
async fn login_clear_during_failing_collector_leaves_no_alert_or_bell_entry() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-login-clr")
        .unwrap();
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new(),
        None,
    );
    let fleet_c = jobs.fleet.clone();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            fleet_c.bump_login_clear("traffmonetizer");
            async move { (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid"}))) }
        }),
    ))
    .await;
    let mut jobs = jobs;
    jobs.overrides = EndpointOverrides::new().with_base("traffmonetizer", &base);
    run_collect(&jobs, None).await;
    let db_alerts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE subject = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(db_alerts, 0, "cleared login must not leave DB alert");
    assert!(
        !jobs
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.platform == "traffmonetizer"),
        "cleared login must not leave live bell entry"
    );
}

#[tokio::test]
async fn live_bell_write_drops_entries_for_logins_cleared_after_read() {
    let (_dir, store) = open_temp_store();
    let jobs = make_jobs(
        store,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new(),
        None,
    );
    let read_gen = jobs.fleet.login_clear_generation();
    jobs.fleet.bump_login_clear("traffmonetizer");
    jobs.fleet.set_collector_alerts_unless_cleared(
        &read_gen,
        vec![
            cashpilot_server_jobs::LiveBellEntry::simple(
                "collector",
                "traffmonetizer",
                "stale error",
            ),
            cashpilot_server_jobs::LiveBellEntry::simple("collector", "honeygain", "still valid"),
        ],
        &jobs.catalog,
    );
    let snap = jobs.fleet.collector_alerts_snapshot();
    assert!(
        !snap.iter().any(|a| a.platform == "traffmonetizer"),
        "cleared login must be stripped on live bell write: {snap:?}"
    );
    assert!(
        snap.iter().any(|a| a.platform == "honeygain"),
        "unrelated login must remain in live bell: {snap:?}"
    );
}

#[tokio::test]
async fn collector_notice_redacts_secrets_from_unmasked_provider_warning() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("mysterium", "running", "{}").unwrap();
    store.set_config("mysterium_email", "m@b.c").unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    // Worker 1 returns a valid node; Worker 2 is unreached and its name carries a secret token.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (1, 'box-ok', 'cid-1', 'http://box1', 'online',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]', '{}', '2099-01-01 00:00:00'),
                        (2, 'box-https://host.test/cb?token=secret999', 'cid-2', 'http://box2', 'online',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]', '{}', '2099-01-01 00:00:00')",
                [],
            )?;
            c.execute(
                "INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency, updated_at)
                 VALUES ('mysterium', '0xmissed1', 1.0, 1.0, 0.0, 'MYST', datetime('now'))",
                [],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    struct PartialWorker;
    impl WorkerCaller for PartialWorker {
        fn get_json(
            &self,
            worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            Box::pin(async move {
                if worker_id == 1 {
                    Ok(
                        json!({"nodes": [{"slug": "mysterium", "node": "0xok1", "balance": 5.0, "lifetime": 5.0}]}),
                    )
                } else {
                    Err("unreachable".to_owned())
                }
            })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async { Ok(()) })
        }
    }
    let base = spawn_http(
        Router::new()
            .route(
                "/auth/login",
                post(|| async { Json(json!({"accessToken": "tok"})) }),
            )
            .route(
                "/node",
                get(|| async {
                    Json(json!({"nodes": [
                        {"identity": "0xok1", "nodeStatus": {"online": true}},
                        {"identity": "0xmissed1", "nodeStatus": {"online": true}}
                    ]}))
                }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("mysterium", &base),
        None,
    );
    let _ = jobs.worker_caller.set(Arc::new(PartialWorker));
    run_collect(&jobs, None).await;
    let bell = jobs.fleet.collector_alerts_snapshot();
    let notice = bell
        .iter()
        .find(|a| a.kind == "notice" && a.platform == "mysterium")
        .unwrap_or_else(|| panic!("expected mysterium notice in {bell:?}"));
    assert!(
        !notice.error.contains("secret999"),
        "secret token in unmasked provider warning must be redacted: {}",
        notice.error
    );
}

#[tokio::test]
async fn gave_up_proxied_copy_device_id_is_checked_for_unlinked_notice() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("earnapp", "running", "{}").unwrap();
    store
        .set_config("earnapp_oauth_token", "tok-proxied-gaveup")
        .unwrap();
    let base_id = "0123456789abcdef0123456789ab9999";
    let copy_id = cashpilot_server_jobs::jobs::retry_device_links::copy_device_id(base_id, 1)
        .expect("derived proxied copy device id");
    assert_ne!(copy_id, base_id);
    let enc_spec = store
        .fernet()
        .encrypt_value(&format!(r#"{{"env":{{"EARNAPP_UUID":"{base_id}"}}}}"#))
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
                 VALUES ('earnapp', 1, ?1)",
                [&enc_spec],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted)
                 VALUES (1, 'unused')",
                [],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug)
                 VALUES (1, 1, 'earnapp')",
                [],
            )?;
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, attempts, first_at, next_at, gave_up)
                 VALUES ('earnapp', ?1, 'box-1', 10, datetime('now', '-2 days'), datetime('now', '-1 day'), 1)",
                [&copy_id],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    // Account already links `base_id`; ONLY the gave-up proxied copy `copy_id` is unlinked!
    let base_id_c = base_id.to_owned();
    let ea_base = spawn_http(
        Router::new()
            .route(
                "/dashboard/api/sec/rotate_xsrf",
                get(|| async { Json(json!({"ok": true})) }),
            )
            .route(
                "/dashboard/api/money",
                get(|| async { Json(json!({"balance": 4.0})) }),
            )
            .route(
                "/dashboard/api/devices",
                get(move || {
                    let id = base_id_c.clone();
                    async move { Json(json!([{"uuid": id}])) }
                }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("earnapp", &ea_base),
        None,
    );
    run_collect(&jobs, None).await;
    let bell = jobs.fleet.collector_alerts_snapshot();
    let notice = bell
        .iter()
        .find(|a| a.kind == "notice" && a.platform == "earnapp")
        .unwrap_or_else(|| panic!("gave-up proxied copy device must emit notice: {bell:?}"));
    assert!(
        notice.devices.iter().any(|d| d.id == copy_id),
        "expected gave-up proxied copy id {copy_id} in {:?}",
        notice.devices
    );
}

#[tokio::test]
async fn payout_below_provider_minimum_is_ignored() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("honeygain", "external", "{}")
        .unwrap();
    store
        .set_config("honeygain_email", "h@example.com")
        .unwrap();
    store.set_config("honeygain_password", "pw").unwrap();
    let stream = store
        .collector_account("honeygain", "honeygain_email", "h@example.com")
        .unwrap()
        .expect("hg stream");
    let yesterday = (chrono::Utc::now().date_naive() - chrono::Duration::days(1)).to_string();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('honeygain', 'server', ?1, ?2, 10.0, 'USD')",
                rusqlite::params![stream, yesterday],
            )
        })
        .unwrap();
    let hg_base = spawn_http(
        Router::new()
            .route(
                "/api/v1/users/tokens",
                post(|| async { Json(json!({"data": {"access_token": "tok"}})) }),
            )
            .route(
                "/api/v1/users/balances",
                // Drop of $5 (10.0 -> 5.0), below honeygain's $20 min payout.
                get(|| async { Json(json!({"data": {"payout": {"usd_cents": 500}}})) }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("honeygain", &hg_base),
        None,
    );
    run_collect(&jobs, None).await;
    let payouts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM payouts WHERE platform = 'honeygain'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        payouts, 0,
        "drop below honeygain $20 min must not create payout"
    );
}

#[tokio::test]
async fn already_disabled_service_suppresses_normal_collector_push() {
    let (_dir, store) = open_temp_store();
    let (hook, pushes) = spawn_webhook_capture().await;
    store
        .save_deployment("honeygain", "external", "{}")
        .unwrap();
    store
        .set_config("honeygain_email", "h@example.com")
        .unwrap();
    store.set_config("honeygain_password", "pw").unwrap();
    let hg_base = spawn_http(
        Router::new()
            .route(
                "/api/v1/users/tokens",
                post(|| async { Json(json!({"data": {"access_token": "tok"}})) }),
            )
            .route(
                "/api/v1/users/balances",
                get(|| async {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": "err"})),
                    )
                }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("honeygain", &hg_base),
        Some(hook),
    );
    {
        let mut g = jobs.fleet.inner.lock().unwrap();
        g.account_disabled
            .insert("honeygain".to_owned(), "disabled".to_owned());
    }
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;
    assert!(
        pushes.lock().unwrap().is_empty(),
        "already-disabled service must suppress normal collector push"
    );
}

#[tokio::test]
async fn android_phone_workers_are_skipped_for_node_figures_and_unread_reaches_bell() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("mysterium", "running", "{}").unwrap();
    store.set_config("mysterium_email", "p@b.c").unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (2, 'phone-1', 'cid-p', 'http://phone1', 'online',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]',
                         '{\"os\":\"android\"}', '2099-01-01 00:00:00')",
                [],
            )
        })
        .unwrap();
    let called_phone = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let called_c = called_phone.clone();
    struct PhoneGuardWorker(Arc<std::sync::atomic::AtomicBool>);
    impl WorkerCaller for PhoneGuardWorker {
        fn get_json(
            &self,
            worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            if worker_id == 2 {
                self.0.store(true, Ordering::SeqCst);
            }
            Box::pin(async { Ok(json!({"nodes": []})) })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async { Ok(()) })
        }
    }
    let base = spawn_http(Router::new().route(
        "/auth/login",
        post(|| async { Json(json!({"accessToken": "tok"})) }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("mysterium", &base),
        None,
    );
    let _ = jobs.worker_caller.set(Arc::new(PhoneGuardWorker(called_c)));
    run_collect(&jobs, None).await;
    assert!(
        !called_phone.load(Ordering::SeqCst),
        "Android phone workers must never be queried for node figures"
    );
    let myst_entry = jobs
        .fleet
        .collector_alerts_snapshot()
        .into_iter()
        .find(|a| a.kind == "collector" && a.platform == "mysterium")
        .expect("mysterium unread entry");
    assert_eq!(
        myst_entry.category.as_deref(),
        Some("unread"),
        "unread error kind must reach live bell category"
    );
}

#[tokio::test]
async fn flatline_suppressed_for_stopped_container_and_failed_collector() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "running", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-flat-guard")
        .unwrap();
    let fail_tm = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_c = fail_tm.clone();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let f = fail_c.load(Ordering::SeqCst);
            async move {
                if f {
                    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({})))
                } else {
                    (StatusCode::OK, Json(json!({"data": {"balance": 5.0}})))
                }
            }
        }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        None,
    );
    run_collect(&jobs, None).await;
    let today = chrono::Utc::now().date_naive();
    let d15 = today - chrono::Duration::days(15);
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
        .with_connection_mut(|c| {
            c.execute(
                "UPDATE deployments SET deployed_at = ?1, status = 'running' WHERE slug = 'traffmonetizer'",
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

    run_collect(&jobs, None).await;
    assert!(
        !jobs
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "flatline"),
        "flatline must be suppressed when container is not running on an online worker"
    );

    store
        .with_connection_mut(|c| {
            c.execute(
                "UPDATE deployments SET status = 'external' WHERE slug = 'traffmonetizer'",
                [],
            )
        })
        .unwrap();
    fail_tm.store(true, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    assert!(
        !jobs
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "flatline"),
        "flatline must be suppressed when collector did not succeed this run"
    );
}

#[tokio::test]
async fn flatline_suppressed_beside_unlinked_device_notice() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("earnapp", "external", "{}").unwrap();
    store
        .set_config("earnapp_oauth_token", "tok-flat-unlinked")
        .unwrap();
    let dev_id = "sdk-node-11111111111111111111111111111111";
    let enc_spec = store
        .fernet()
        .encrypt_value(&format!(r#"{{"env":{{"EARNAPP_UUID":"{dev_id}"}}}}"#))
        .unwrap();
    let ea_base = spawn_http(
        Router::new()
            .route(
                "/dashboard/api/sec/rotate_xsrf",
                get(|| async { Json(json!({"ok": true})) }),
            )
            .route(
                "/dashboard/api/money",
                get(|| async { Json(json!({"balance": 5.0})) }),
            )
            .route("/dashboard/api/devices", get(|| async { Json(json!([])) })),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("earnapp", &ea_base),
        None,
    );
    run_collect(&jobs, None).await;
    let today = chrono::Utc::now().date_naive();
    let d15 = today - chrono::Duration::days(15);
    let (source, account_id): (String, String) = store
        .with_connection(|c| {
            c.query_row(
                "SELECT source, account_id FROM earnings WHERE platform = 'earnapp' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    store
        .with_connection_mut(|c| {
            c.execute(
                "UPDATE deployments SET deployed_at = ?1, status = 'external' WHERE slug = 'earnapp'",
                rusqlite::params![format!("{d15}T00:00:00+00:00")],
            )?;
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (1, 'box-1', 'cid-1', 'http://box1', 'online', '[]', '{}', '2099-01-01 00:00:00')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted)
                 VALUES ('earnapp', 1, ?1)",
                [&enc_spec],
            )?;
            for days_ago in 1..=12 {
                let d = today - chrono::Duration::days(days_ago);
                c.execute(
                    "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                     VALUES ('earnapp', ?1, ?2, ?3, 5.0, 'USD')",
                    rusqlite::params![source, account_id, d.to_string()],
                )?;
            }
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    run_collect(&jobs, None).await;
    let bell = jobs.fleet.collector_alerts_snapshot();
    assert!(
        bell.iter()
            .any(|a| a.kind == "notice" && a.platform == "earnapp"),
        "unlinked device notice must be present: {bell:?}"
    );
    assert!(
        !bell
            .iter()
            .any(|a| a.kind == "flatline" && a.platform == "earnapp"),
        "flatline must be suppressed beside an unlinked device notice: {bell:?}"
    );
}

#[tokio::test]
async fn flatline_cooldown_suppresses_repeat_push_after_one_year() {
    let (_dir, store) = open_temp_store();
    let (hook, pushes) = spawn_webhook_capture().await;
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-flat-cd")
        .unwrap();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 5.0}})) }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        Some(hook),
    );
    run_collect(&jobs, None).await;
    let today = chrono::Utc::now().date_naive();
    let d15 = today - chrono::Duration::days(15);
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
        .with_connection_mut(|c| {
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
            // Existing flatline alert recorded 1 year ago (> 24h, < 10 years): must NOT push again.
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('flatline', 'traffmonetizer', 'already notified a year ago', datetime('now', '-365 days'))",
                [],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;
    assert!(
        pushes.lock().unwrap().is_empty(),
        "flatline must not re-push after 1 year while still flat: {:?}",
        *pushes.lock().unwrap()
    );
}

#[tokio::test]
async fn flatline_growth_clears_stored_row_so_next_flat_period_pushes_again() {
    let (_dir, store) = open_temp_store();
    let (hook, pushes) = spawn_webhook_capture().await;
    let balance = Arc::new(Mutex::new(5.0_f64));
    let bal_c = balance.clone();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-flat-clear")
        .unwrap();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let b = *bal_c.lock().unwrap();
            async move { Json(json!({"data": {"balance": b}})) }
        }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        Some(hook),
    );
    run_collect(&jobs, None).await;
    let today = chrono::Utc::now().date_naive();
    let d15 = today - chrono::Duration::days(15);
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
        .with_connection_mut(|c| {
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

    // First flat period sends 1 push and stores the flatline row.
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;
    assert_eq!(pushes.lock().unwrap().len(), 1);

    // Growth clears the stored flatline row in `alerts`.
    *balance.lock().unwrap() = 7.0;
    run_collect(&jobs, None).await;
    let stored_after_growth: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'flatline' AND subject = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        stored_after_growth, 0,
        "growth must clear the stored flatline alert row"
    );

    // A later flat period (new flat rows at 7.0) must push again because the old row was cleared.
    store
        .with_connection_mut(|c| {
            c.execute(
                "UPDATE earnings SET balance = 7.0 WHERE platform = 'traffmonetizer'",
                [],
            )
        })
        .unwrap();
    run_collect(&jobs, None).await;
    jobs.fleet.drain_pushes(Duration::from_secs(2)).await;
    assert_eq!(
        pushes.lock().unwrap().len(),
        2,
        "a new flat period after recovery must push again"
    );
}

#[tokio::test]
async fn balance_read_timestamp_saved_for_account_disabled_service() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("iproyal", "external", "{}").unwrap();
    store.set_config("iproyal_email", "ip@example.com").unwrap();
    store.set_config("iproyal_password", "pw").unwrap();
    let base = spawn_http(
        Router::new()
            .route(
                "/api/v1/users/tokens",
                post(|| async { Json(json!({"access_token": "tok"})) }),
            )
            .route(
                "/api/v1/users/me/balance-dashboard",
                get(|| async { Json(json!({"balance": 4.25})) }),
            ),
    )
    .await;
    let mut jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("iproyal", &base),
        None,
    );
    jobs.catalog = catalog_with_active(&jobs.catalog, "iproyal");
    run_collect(&jobs, None).await;
    assert!(
        store
            .get_config("_balance_read_at:iproyal")
            .unwrap()
            .is_some(),
        "successful iproyal read must persist _balance_read_at:iproyal"
    );
}

#[tokio::test]
async fn missing_payout_account_keeps_prior_live_collector_alert() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("repocket", "external", "{}").unwrap();
    store
        .set_config("repocket_email", "rp@example.com")
        .unwrap();
    store.set_config("repocket_password", "pw").unwrap();
    let store_c = store.clone();
    let base = spawn_http(
        Router::new()
            .route(
                "/v1/accounts:signInWithPassword",
                post(move || {
                    let s = store_c.clone();
                    async move {
                        let _ = s.delete_config("repocket_email");
                        Json(json!({"idToken": "id-tok", "refreshToken": "ref-tok"}))
                    }
                }),
            )
            .route(
                "/api/reports/current",
                get(|| async { Json(json!({"centsCredited": 500})) }),
            ),
    )
    .await;
    let mut jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new()
            .with_base("repocket_firebase", &base)
            .with_base("repocket", &base),
        None,
    );
    jobs.catalog = catalog_with_active(&jobs.catalog, "repocket");
    jobs.fleet.set_collector_alerts_with_disabled(
        vec![cashpilot_server_jobs::LiveBellEntry::simple(
            "collector",
            "repocket",
            "prior repocket error",
        )],
        &jobs.catalog,
    );
    run_collect(&jobs, None).await;
    assert!(
        jobs.fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "collector"
                && a.platform == "repocket"
                && a.error == "prior repocket error"),
        "missing/changed payout account must keep prior live collector alert"
    );
}

#[tokio::test]
async fn missing_collector_account_stream_keeps_prior_live_collector_alert() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-stream-miss")
        .unwrap();
    // Pre-seed a conflicting `setting` in `collector_accounts` so `collector_account()`
    // returns `Ok(None)` for `traffmonetizer_token` without failing.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO collector_accounts (platform, account_id, setting)
                 VALUES ('traffmonetizer', 'old-stream', 'other_setting')",
                [],
            )
        })
        .unwrap();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 8.0}})) }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        None,
    );
    jobs.fleet.set_collector_alerts_with_disabled(
        vec![cashpilot_server_jobs::LiveBellEntry::simple(
            "collector",
            "traffmonetizer",
            "prior traffmonetizer error",
        )],
        &jobs.catalog,
    );
    run_collect(&jobs, None).await;
    assert!(
        jobs.fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "collector"
                && a.platform == "traffmonetizer"
                && a.error == "prior traffmonetizer error"),
        "missing collector account stream must keep prior live collector alert"
    );
}

#[tokio::test]
async fn mysterium_known_node_from_db_produces_last_reading_explanation() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("mysterium", "running", "{}").unwrap();
    store.set_config("mysterium_email", "k@b.c").unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    // Seed node_earnings directly (no prior collection run) so ONLY the known_nodes path supplies it.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency, updated_at)
                 VALUES ('mysterium', '0xknown-db-1', 4.0, 4.0, 0.0, 'MYST', datetime('now'))",
                [],
            )
        })
        .unwrap();
    let base = spawn_http(
        Router::new()
            .route(
                "/auth/login",
                post(|| async { Json(json!({"accessToken": "tok"})) }),
            )
            .route(
                "/node",
                get(|| async {
                    Json(json!({"nodes": [{"identity": "0xknown-db-1", "nodeStatus": {"online": true}}]}))
                }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("mysterium", &base),
        None,
    );
    run_collect(&jobs, None).await;
    let bell = jobs.fleet.collector_alerts_snapshot();
    assert!(
        bell.iter().any(|a| {
            a.platform == "mysterium"
                && a.error.contains("0xknown-db-1")
                && a.error.contains("the balance uses its last reading")
        }),
        "known node from DB must trigger missed/last-reading explanation: {bell:?}"
    );
}

#[tokio::test]
async fn mysterium_settling_worker_suppresses_missing_node_notice_on_first_run() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("mysterium", "running", "{}").unwrap();
    store.set_config("mysterium_email", "s@b.c").unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    // Worker 1 is fresh and reports 0xread1; Worker 2 is online with an old heartbeat
    // (< process_started_at) so `workers_settling` is true on the first run.
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (1, 'box-1', 'cid-1', 'http://box1', 'online',
                         '[{\"slug\":\"mysterium\",\"status\":\"running\"}]', '{}', '2099-01-01 00:00:00'),
                        (2, 'box-settling', 'cid-2', 'http://box2', 'online',
                         '[]', '{}', '2020-01-01 00:00:00')",
                [],
            )
        })
        .unwrap();
    struct OneNodeWorker;
    impl WorkerCaller for OneNodeWorker {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            Box::pin(async {
                Ok(
                    json!({"nodes": [{"slug": "mysterium", "node": "0xread1", "balance": 5.0, "lifetime": 5.0}]}),
                )
            })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            Box::pin(async { Ok(()) })
        }
    }
    let base = spawn_http(
        Router::new()
            .route(
                "/auth/login",
                post(|| async { Json(json!({"accessToken": "tok"})) }),
            )
            .route(
                "/node",
                get(|| async {
                    Json(json!({"nodes": [
                        {"identity": "0xread1", "nodeStatus": {"online": true}},
                        {"identity": "0xunseen-settling", "nodeStatus": {"online": true}}
                    ]}))
                }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("mysterium", &base),
        None,
    );
    let _ = jobs.worker_caller.set(Arc::new(OneNodeWorker));
    run_collect(&jobs, None).await;
    let bell = jobs.fleet.collector_alerts_snapshot();
    assert!(
        !bell
            .iter()
            .any(|a| a.kind == "notice" && a.platform == "mysterium"),
        "settling worker must suppress unseen-node notice on first run: {bell:?}"
    );
}

#[tokio::test]
async fn refused_payout_alert_keeps_run_going_and_saves_next_service() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("honeygain", "external", "{}")
        .unwrap();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("honeygain_email", "h@example.com")
        .unwrap();
    store.set_config("honeygain_password", "pw").unwrap();
    store
        .set_config("traffmonetizer_token", "tok-after-payout")
        .unwrap();
    let hg_stream = store
        .collector_account("honeygain", "honeygain_email", "h@example.com")
        .unwrap()
        .expect("hg stream");
    let tm_stream = store
        .collector_account("traffmonetizer", "traffmonetizer_token", "tok-after-payout")
        .unwrap()
        .expect("tm stream");
    let yesterday = (chrono::Utc::now().date_naive() - chrono::Duration::days(1)).to_string();
    store
        .with_connection_mut(|c| {
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('honeygain', 'server', ?1, ?2, 45.0, 'USD'),
                        ('traffmonetizer', 'server', ?3, ?2, 3.0, 'USD')",
                rusqlite::params![hg_stream, yesterday, tm_stream],
            )?;
            c.execute_batch(
                "CREATE TRIGGER refuse_payout_alert BEFORE INSERT ON alerts \
                 WHEN NEW.kind = 'payout' \
                 BEGIN SELECT RAISE(ABORT, 'payout alert refused'); END;",
            )
        })
        .unwrap();

    let base = spawn_http(
        Router::new()
            .route(
                "/api/v1/users/tokens",
                post(|| async { Json(json!({"data": {"access_token": "tok"}})) }),
            )
            .route(
                "/api/v1/users/balances",
                // Drop from 45.0 -> 5.0 triggers probable payout (>= $20).
                get(|| async { Json(json!({"data": {"payout": {"usd_cents": 500}}})) }),
            )
            .route(
                "/api/app_user/get_balance",
                get(|| async { Json(json!({"data": {"balance": 4.0}})) }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new()
            .with_base("honeygain", &base)
            .with_base("traffmonetizer", &base),
        None,
    );
    let outcome = run_collect(&jobs, None).await;
    assert_eq!(
        outcome,
        Outcome::Collection {
            configured: 2,
            platforms_ok: 2,
        },
        "refused payout alert must not fail the collection run"
    );
    let today = chrono::Utc::now().date_naive().to_string();
    let tm_bal: f64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT balance FROM earnings WHERE platform = 'traffmonetizer' AND date = ?1",
                [&today],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!((tm_bal - 4.0).abs() < 1e-6, "next service must be saved");
}

#[tokio::test]
async fn refused_notice_alert_write_fails_collection_run() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("earnapp", "running", "{}").unwrap();
    store
        .set_config("earnapp_oauth_token", "tok-notice-err")
        .unwrap();
    let enc_spec = store
        .fernet()
        .encrypt_value(r#"{"env":{"EARNAPP_UUID":"sdk-node-0123456789abcdef0123456789ab9999"}}"#)
        .unwrap();
    store
        .with_connection_mut(|c| {
            c.execute(
                "INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                 VALUES (1, 'box-1', 'cid-1', 'http://box1', 'online', '[]', '{}', '2099-01-01 00:00:00')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted)
                 VALUES ('earnapp', 1, ?1)",
                [&enc_spec],
            )?;
            c.execute_batch(
                "CREATE TRIGGER refuse_notice_alert BEFORE INSERT ON alerts \
                 WHEN NEW.kind = 'notice' \
                 BEGIN SELECT RAISE(ABORT, 'notice alert refused'); END;",
            )
        })
        .unwrap();
    let ea_base = spawn_http(
        Router::new()
            .route(
                "/dashboard/api/sec/rotate_xsrf",
                get(|| async { Json(json!({"ok": true})) }),
            )
            .route(
                "/dashboard/api/money",
                get(|| async { Json(json!({"balance": 4.0})) }),
            )
            .route("/dashboard/api/devices", get(|| async { Json(json!([])) })),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("earnapp", &ea_base),
        None,
    );
    // Mark earnapp as previously noticing so this run attempts record_alert_sync("notice", ...).
    jobs.fleet.set_collector_alerts_with_disabled(
        vec![cashpilot_server_jobs::LiveBellEntry::simple(
            "notice",
            "earnapp",
            "prior notice",
        )],
        &jobs.catalog,
    );
    assert_eq!(
        run_collect(&jobs, None).await,
        Outcome::Failed,
        "refused notice alert write must fail the collection run"
    );
}

#[tokio::test]
async fn recovery_after_disabled_clears_stored_collector_alert_row() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-rec-clear")
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at)
                 VALUES ('collector', 'traffmonetizer', 'old error before disabled', datetime('now'))",
                [],
            )
        })
        .unwrap();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(|| async { Json(json!({"data": {"balance": 6.0}})) }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        None,
    );
    // Live bell is empty (as when account_disabled previously hid the collector entry).
    run_collect(&jobs, None).await;
    let remaining: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'collector' AND subject = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        remaining, 0,
        "good read must clear stored collector alert row even when live bell did not list it"
    );
}

#[tokio::test]
async fn superseded_run_stops_saving_inside_step4_loop() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-step4-loop")
        .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let gate = Arc::new(tokio::sync::Notify::new());
    let e_c = entered.clone();
    let g_c = gate.clone();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let e = e_c.clone();
            let g = g_c.clone();
            async move {
                e.notify_one();
                g.notified().await;
                Json(json!({"data": {"balance": 19.0}}))
            }
        }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        None,
    );
    let jobs_bg = jobs.clone();
    let task = tokio::spawn(async move { run_collect(&jobs_bg, None).await });
    entered.notified().await;

    // Hold the store lock while releasing the HTTP gate so step 4 passes its entry check
    // and pauses at `retrying_device_ids` before the per-service loop; then supersede the run.
    let store_hold = store.clone();
    let fleet_hold = jobs.fleet.clone();
    let release_hold = Arc::new(tokio::sync::Notify::new());
    let release_c = release_hold.clone();
    let locker = tokio::task::spawn_blocking(move || {
        let _ = store_hold.with_connection(|_| {
            // Signal test to release HTTP gate while we hold the SQLite connection lock.
            release_c.notify_one();
            std::thread::sleep(Duration::from_millis(80));
            fleet_hold.begin_collection_run();
            Ok::<(), rusqlite::Error>(())
        });
    });
    release_hold.notified().await;
    gate.notify_one();
    locker.await.unwrap();

    assert_eq!(task.await.unwrap(), Outcome::Cancelled);
    let count: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM earnings WHERE platform = 'traffmonetizer'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        count, 0,
        "run superseded before per-service loop must not save earnings"
    );
}

#[tokio::test]
async fn cancelling_run_collect_aborts_in_flight_provider_request() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-abort-req")
        .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let e_c = entered.clone();
    let d_c = dropped.clone();

    struct DropFlag(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let e = e_c.clone();
            let d = d_c.clone();
            async move {
                let _guard = DropFlag(d);
                e.notify_one();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Json(json!({"data": {"balance": 1.0}}))
            }
        }),
    ))
    .await;
    let jobs = make_jobs(
        store,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        None,
    );
    let task = tokio::spawn(async move { run_collect(&jobs, None).await });
    entered.notified().await;
    task.abort();
    let _ = task.await;

    for _ in 0..50 {
        if dropped.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        dropped.load(Ordering::SeqCst),
        "aborting run_collect must cancel the in-flight provider request"
    );
}

#[tokio::test]
async fn flatline_skips_bad_dates_and_handles_infinite_balances() {
    let (_dir, store) = open_temp_store();
    let today = chrono::Utc::now().date_naive();
    let d12 = today - chrono::Duration::days(12);
    store
        .with_connection(|c| {
            for (plat, src, acc) in [
                ("traffmonetizer", "server", "acc-good"),
                ("bad_dates", "server", "acc-bad"),
                ("inf_bal", "server", "acc-inf"),
            ] {
                c.execute(
                    "INSERT OR IGNORE INTO source_accounts (platform, source, account_id) VALUES (?1, ?2, ?3)",
                    rusqlite::params![plat, src, acc],
                )?;
            }
            // Good flat service with timestamped date string.
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('traffmonetizer', 'server', 'acc-good', ?1, 5.0, 'USD'),
                        ('traffmonetizer', 'server', 'acc-good', ?2, 5.0, 'USD')",
                rusqlite::params![format!("{d12}T12:00:00Z"), format!("{today}T12:00:00Z")],
            )?;
            // Bad dates sorting both before and after today, plus empty date.
            for bad in ["0000-bad", "", "unknown", "2026-13-45"] {
                c.execute(
                    "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                     VALUES ('bad_dates', 'server', 'acc-bad', ?1, 1.0, 'USD')",
                    [bad],
                )?;
            }
            // Infinite balance (SQLite stores 9e999 as +Inf).
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('inf_bal', 'server', 'acc-inf', ?1, 9e999, 'USD')",
                [today.to_string()],
            )?;
            Ok::<(), rusqlite::Error>(())
        })
        .unwrap();

    let series = store
        .with_connection(|c| cashpilot_reading_health::query_flatline_readings(c, today))
        .expect("bad dates and infinite balances must not fail query_flatline_readings");
    let tm = series
        .get("traffmonetizer")
        .expect("good platform must remain present");
    assert_eq!(tm.len(), 2);
    assert!(
        cashpilot_reading_health::quiet_verdict(tm, today, None, None).is_some(),
        "flat service must still be detected alongside bad-date and infinite-balance rows"
    );
    assert!(
        !series.contains_key("bad_dates"),
        "bad-date rows must be skipped"
    );
    assert!(
        series
            .get("inf_bal")
            .is_some_and(|rows| rows.len() == 1 && rows[0].balance.is_infinite()),
        "infinite balance row must be retained without error"
    );
}

#[tokio::test]
async fn flatline_halfway_failure_preserves_prior_entries_and_appends_error() {
    let (_dir, store) = open_temp_store();
    store
        .save_deployment("honeygain", "external", "{}")
        .unwrap();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("honeygain_email", "h@example.com")
        .unwrap();
    store.set_config("honeygain_password", "pw").unwrap();
    store
        .set_config("traffmonetizer_token", "tok-half-flat")
        .unwrap();
    let base = spawn_http(
        Router::new()
            .route(
                "/api/v1/users/tokens",
                post(|| async { Json(json!({"data": {"access_token": "tok"}})) }),
            )
            .route(
                "/api/v1/users/balances",
                get(|| async { Json(json!({"data": {"payout": {"usd_cents": 500}}})) }),
            )
            .route(
                "/api/app_user/get_balance",
                get(|| async { Json(json!({"data": {"balance": 5.0}})) }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new()
            .with_base("honeygain", &base)
            .with_base("traffmonetizer", &base),
        None,
    );
    run_collect(&jobs, None).await;
    let today = chrono::Utc::now().date_naive();
    let d15 = today - chrono::Duration::days(15);
    for slug in ["honeygain", "traffmonetizer"] {
        let (source, account_id): (String, String) = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT source, account_id FROM earnings WHERE platform = ?1 LIMIT 1",
                    [slug],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap();
        store
            .with_connection_mut(|c| {
                c.execute(
                    "UPDATE deployments SET deployed_at = ?1, status = 'external' WHERE slug = ?2",
                    rusqlite::params![format!("{d15}T00:00:00+00:00"), slug],
                )?;
                for days_ago in 1..=12 {
                    let d = today - chrono::Duration::days(days_ago);
                    c.execute(
                        "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                         VALUES (?1, ?2, ?3, ?4, 5.0, 'USD')",
                        rusqlite::params![slug, source, account_id, d.to_string()],
                    )?;
                }
                Ok::<(), rusqlite::Error>(())
            })
            .unwrap();
    }
    // Refuse ONLY the second service's flatline alert write (traffmonetizer sorts after honeygain).
    store
        .with_connection_mut(|c| {
            c.execute_batch(
                "CREATE TRIGGER refuse_second_flatline BEFORE INSERT ON alerts \
                 WHEN NEW.kind = 'flatline' AND NEW.subject = 'traffmonetizer' \
                 BEGIN SELECT RAISE(ABORT, 'second flatline refused'); END;",
            )
        })
        .unwrap();

    run_collect(&jobs, None).await;
    let bell = jobs.fleet.collector_alerts_snapshot();
    assert!(
        bell.iter()
            .any(|a| a.kind == "flatline" && a.platform == "honeygain"),
        "first flatline entry must be preserved on halfway failure: {bell:?}"
    );
    assert!(
        bell.iter()
            .any(|a| a.kind == "flatline" && a.platform == "traffmonetizer"),
        "second flatline entry already pushed before alert write must be preserved: {bell:?}"
    );
    assert!(
        bell.iter().any(|a| {
            a.kind == "flatline"
                && a.platform == "flatline check"
                && a.error.contains("The flatline check itself failed")
        }),
        "flatline check failure entry must be appended: {bell:?}"
    );
}

#[tokio::test]
async fn timed_out_collection_run_stops_saving_and_pushing() {
    use cashpilot_scheduler::{Action, Clock, Config, Job, Restored, Scheduler};
    use cashpilot_scheduler_runtime::Jobs as _;

    let (_dir, store) = open_temp_store();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "tok-timeout-cancel")
        .unwrap();

    // Seed a prior balance so a balance drop would also try to push a payout alert if saved.
    let yesterday = (chrono::Utc::now().date_naive() - chrono::Duration::days(1)).to_string();
    let cfg = store.get_all_config().unwrap();
    let stream = cashpilot_collectors_live::login_fingerprint("traffmonetizer", &cfg)
        .unwrap_or_else(|| "legacy".to_owned());
    store
        .with_connection(|c| {
            c.execute(
                "INSERT OR IGNORE INTO source_accounts (platform, source, account_id)
                 VALUES ('traffmonetizer', 'server', ?1)",
                [&stream],
            )?;
            c.execute(
                "INSERT INTO earnings (platform, source, account_id, date, balance, currency)
                 VALUES ('traffmonetizer', 'server', ?1, ?2, 25.0, 'USD')",
                rusqlite::params![&stream, &yesterday],
            )
        })
        .unwrap();

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let e_c = entered.clone();
    let r_c = release.clone();
    let base = spawn_http(Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let e = e_c.clone();
            let r = r_c.clone();
            async move {
                e.notify_one();
                r.notified().await;
                Json(json!({"data": {"balance": 1.0}}))
            }
        }),
    ))
    .await;

    let push_hits = Arc::new(AtomicUsize::new(0));
    let ph = push_hits.clone();
    let ntfy_base = spawn_http(Router::new().fallback(move || {
        let ph = ph.clone();
        async move {
            ph.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    }))
    .await;

    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("traffmonetizer", &base),
        Some(format!("{ntfy_base}/alerts")),
    );

    let jobs_run = jobs.clone();
    let handle = tokio::spawn(async move { run_collect(&jobs_run, None).await });
    entered.notified().await;

    // Produce a real scheduler timeout cancel action and deliver it to `ServerJobs::observe`.
    let t0 = Clock {
        wall: Duration::from_secs(1_700_000_000),
        monotonic: Duration::ZERO,
    };
    let (mut sched, _) = Scheduler::start(Config::default(), t0, t0, Restored::default());
    let start_actions = sched.collect_now(t0);
    let run = start_actions
        .into_iter()
        .find_map(|a| match a {
            Action::BeginCollection(r) if r.job == Job::Collect => Some(r),
            _ => None,
        })
        .expect("scheduler must start collection run");
    let _ = sched.collection_started(run, t0, true);
    let cancel_action = sched
        .tick(Clock {
            wall: t0.wall + Duration::from_secs(3600),
            monotonic: Duration::from_secs(3600),
        })
        .into_iter()
        .find(|a| matches!(a, Action::Cancel(r) if r.job == Job::Collect))
        .expect("scheduler must emit Action::Cancel for timed-out collection");
    jobs.observe(cancel_action);

    // Release the provider answer after cancel: step 4 must see the raised run ID and save nothing.
    release.notify_one();
    let _ = handle.await.unwrap();
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;

    let today = chrono::Utc::now().date_naive().to_string();
    let saved_today: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM earnings WHERE platform = 'traffmonetizer' AND date = ?1",
                [&today],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        saved_today, 0,
        "timed-out collection run must not save earnings after Action::Cancel"
    );
    assert_eq!(
        push_hits.load(Ordering::SeqCst),
        0,
        "timed-out collection run must not push alerts after Action::Cancel"
    );
}

#[tokio::test]
async fn unreadable_latest_balance_does_not_abort_other_collectors() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("ocean", "external", "{}").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store.set_config("traffmonetizer_token", "tok-p2a").unwrap();

    // Seed an unreadable non-numeric balance for `ocean` so `get_latest_balance` fails f64 decode.
    let ocean_stream = store
        .collector_account(
            "ocean",
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap()
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source, account_id)
                 VALUES ('ocean', 'not-a-float', 'BTC', '2026-06-01', 'server', ?1)",
                [&ocean_stream],
            )
        })
        .unwrap();

    let base = spawn_http(
        Router::new()
            .route(
                "/v1/statsnap/{addr}",
                get(|| async {
                    Json(json!({"result": {"unpaid": "0.02", "hashrate_300s": "500"}}))
                }),
            )
            .route(
                "/api/app_user/get_balance",
                get(|| async { Json(json!({"data": {"balance": 12.5}})) }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new()
            .with_base("ocean", &base)
            .with_base("traffmonetizer", &base),
        None,
    );

    let outcome = run_collect(&jobs, None).await;
    assert_eq!(
        outcome,
        Outcome::Collection {
            configured: 2,
            platforms_ok: 2,
        },
        "one unreadable latest balance must not abort setup for all services"
    );
    let tm_bal: f64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT balance FROM earnings WHERE platform = 'traffmonetizer' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!((tm_bal - 12.5).abs() < 1e-6);
}

#[tokio::test]
async fn unreadable_payout_account_isolates_to_its_own_service() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("repocket", "external", "{}").unwrap();
    store
        .set_config("repocket_email", "rp-p2b@example.com")
        .unwrap();
    store.set_config("repocket_password", "pw").unwrap();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store.set_config("traffmonetizer_token", "tok-p2b").unwrap();

    // Seed a prior repocket balance of 25.0 and corrupt `updated_at` on `repocket_email` to a BLOB
    // so `payout_account("repocket_email")` fails while `get_all_config` still reads `value`.
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source, account_id, created_at)
                 VALUES ('repocket', 25.0, 'USD', '2026-06-01', 'server', '', '2026-06-01 00:00:00')",
                [],
            )?;
            c.execute(
                "UPDATE config SET updated_at = X'deadbeef' WHERE key = 'repocket_email'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let base = spawn_http(
        Router::new()
            .route(
                "/v1/accounts:signInWithPassword",
                post(|| async { Json(json!({"idToken": "id-tok", "refreshToken": "ref-tok"})) }),
            )
            .route(
                "/api/reports/current",
                get(|| async { Json(json!({"centsCredited": 0})) }),
            )
            .route(
                "/api/app_user/get_balance",
                get(|| async { Json(json!({"data": {"balance": 9.25}})) }),
            ),
    )
    .await;
    let mut jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new()
            .with_base("repocket_firebase", &base)
            .with_base("repocket", &base)
            .with_base("traffmonetizer", &base),
        None,
    );
    jobs.catalog = catalog_with_active(&jobs.catalog, "repocket");

    let outcome = run_collect(&jobs, None).await;
    assert_eq!(
        outcome,
        Outcome::Collection {
            configured: 2,
            platforms_ok: 1,
        },
        "unreadable payout_account must isolate to repocket and let traffmonetizer succeed"
    );
    let tm_bal: f64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT balance FROM earnings WHERE platform = 'traffmonetizer' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert!((tm_bal - 9.25).abs() < 1e-6);

    let repocket_payouts: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM payouts WHERE platform = 'repocket'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        repocket_payouts, 0,
        "unreadable payout_account must not lead to a payout decision for repocket"
    );
}

#[tokio::test]
async fn ocean_error_after_account_change_is_dropped() {
    let (_dir, store) = open_temp_store();
    store.save_deployment("ocean", "external", "{}").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qoldaddress0000000000000000000000000000",
        )
        .unwrap();

    let store_c = store.clone();
    let base = spawn_http(Router::new().route(
        "/v1/statsnap/{addr}",
        get(move || {
            let s = store_c.clone();
            async move {
                // Rotate the Ocean address while the request is in flight: SQLite trigger
                // deletes the old `collector_accounts` row.
                let _ = s.set_config(
                    "ocean_address",
                    "bc1qnewaddress1111111111111111111111111111",
                );
                Json(json!({"error": "old address invalid"}))
            }
        }),
    ))
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("ocean", &base),
        None,
    );

    run_collect(&jobs, None).await;

    let alert_rows: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'collector' AND subject = 'ocean'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        alert_rows, 0,
        "Ocean error from stale address must not record a collector alert"
    );
    assert!(
        !jobs
            .fleet
            .collector_alerts_snapshot()
            .iter()
            .any(|a| a.kind == "collector" && a.platform == "ocean"),
        "Ocean error from stale address must not appear in live bell"
    );
}

#[tokio::test]
async fn login_cleared_while_waiting_for_account_disabled_lock_does_not_publish_disabled() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let (_dir, store) = open_temp_store();
    // Deploy `ocean` first (returns Account disabled) and `traffmonetizer` second (writes an
    // earning in Step 4 after `ocean` has already passed Step 4's `login_cleared_since` check).
    store.save_deployment("ocean", "external", "{}").unwrap();
    store
        .set_config(
            "ocean_address",
            "bc1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
        )
        .unwrap();
    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store.set_config("traffmonetizer_token", "tok-p7").unwrap();

    let base = spawn_http(
        Router::new()
            .route(
                "/v1/statsnap/{addr}",
                get(|| async { Json(json!({"error": "Account disabled by provider"})) }),
            )
            .route(
                "/api/app_user/get_balance",
                get(|| async { Json(json!({"data": {"balance": 3.0}})) }),
            ),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new()
            .with_base("ocean", &base)
            .with_base("traffmonetizer", &base),
        None,
    );

    // Hold `account_disabled_lock` so Step 5 blocks right before publishing `disabled_now`.
    let lock_guard = jobs.fleet.account_disabled_lock.lock().await;
    let cleared_notify = Arc::new(tokio::sync::Notify::new());
    let cn_bg = cleared_notify.clone();
    let fleet_bg = jobs.fleet.clone();
    let bumped = Arc::new(AtomicUsize::new(0));
    store.with_connection(|c| {
        c.authorizer(Some(move |ctx: AuthContext<'_>| {
            if matches!(
                ctx.action,
                AuthAction::Insert {
                    table_name: "earnings",
                }
            ) && bumped.fetch_add(1, Ordering::SeqCst) == 0
            {
                fleet_bg.bump_login_clear("ocean");
                cn_bg.notify_one();
            }
            Authorization::Allow
        }));
    });

    let jobs_run = jobs.clone();
    let handle = tokio::spawn(async move { run_collect(&jobs_run, None).await });

    // Wait deterministically until Step 4 has processed `ocean` into `disabled_now` and bumped
    // `ocean`'s login-clear generation during `traffmonetizer`'s `save_earning`.
    cleared_notify.notified().await;
    drop(lock_guard);

    let _ = handle.await.unwrap();
    store.with_connection(|c| {
        c.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    });

    let says_disabled = jobs
        .fleet
        .inner
        .lock()
        .unwrap()
        .collector_says_disabled
        .contains_key("ocean");
    assert!(
        !says_disabled,
        "login cleared before Step 5 must not publish ocean into collector_says_disabled"
    );
    let active_disabled = jobs
        .fleet
        .inner
        .lock()
        .unwrap()
        .account_disabled
        .contains_key("ocean");
    assert!(
        !active_disabled,
        "login cleared before Step 5 must not publish ocean into account_disabled"
    );
}

/// The log is the only place this is said, so a child process runs the collections and this
/// test reads what it logged.
#[tokio::test]
async fn readings_without_a_rate_are_logged_once_per_change() {
    const CHILD: &str = "CASHPILOT_TEST_UNPRICED_LOG_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "readings_without_a_rate_are_logged_once_per_change",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr).into_owned();
        assert!(child.status.success(), "{log}");
        let said: Vec<&str> = log
            .lines()
            .filter(|l| l.starts_with("step ") || l.contains("USD rate"))
            .collect();
        let missing = |names: &str| {
            format!(
                "WARNING: Earnings readings from {names} have no usable USD rate and are left out \
                 of the totals, which are therefore too low."
            )
        };
        let again = "Every earnings reading of the last 30 days has a USD rate again.";
        assert_eq!(
            said,
            [
                "step nothing missing",
                "step one service",
                &missing("mysterium"),
                "step two services",
                &missing("anyone-protocol, mysterium"),
                "step all priced",
                again,
                "step missing again",
                &missing("mysterium"),
            ]
        );
        return;
    }

    let (_dir, store) = open_temp_store();
    let client = HttpClient::default().with_retry_backoff(Duration::ZERO);
    let jobs = make_jobs(store.clone(), client, EndpointOverrides::new(), None);
    let run = |sql: &str| store.with_connection(|c| c.execute_batch(sql)).unwrap();
    let add = |platform: &str, currency: &str, days_ago: u32, source: &str, rate: &str| {
        run(&format!(
            "INSERT INTO earnings (platform, source, account_id, date, balance, currency, fx_rate_usd)
             VALUES ('{platform}', '{source}', '', date('now', '-{days_ago} days'), 10.0, '{currency}', {rate})"
        ));
    };

    // Points are not money, and an old reading is in no total. Linked accounts share one reading
    // a day, so the server's rate is enough for them.
    add("grass", "GRASS", 1, "server", "NULL");
    add("storj", "STORJ", 40, "server", "NULL");
    add("bitping", "SOL", 1, "server", "150.0");
    add("bitping", "SOL", 1, "client-1", "NULL");
    run("INSERT INTO account_rules (stream, effective, canonical)
         SELECT id, '2020-01-01', 'one-account' FROM source_accounts WHERE platform = 'bitping'");
    add("honeygain", "USD", 1, "server", "NULL");
    let steps: [(&str, &dyn Fn()); 5] = [
        ("nothing missing", &|| {}),
        ("one service", &|| {
            // Not linked: the rate of the server's reading does not price the one of a Desktop.
            add("mysterium", "MYST", 1, "server", "0.3");
            add("mysterium", "MYST", 1, "client-1", "NULL");
        }),
        ("two services", &|| {
            add("anyone-protocol", "ANYONE", 1, "server", "NULL");
        }),
        ("all priced", &|| {
            run("UPDATE earnings SET fx_rate_usd = 0.1 WHERE fx_rate_usd IS NULL");
        }),
        ("missing again", &|| {
            add("mysterium", "MYST", 0, "server", "NULL");
        }),
    ];
    for (name, change) in steps {
        eprintln!("step {name}");
        change();
        for _ in 0..3 {
            run_collect(&jobs, None).await;
        }
    }
}

type NodeAnswers = Arc<Mutex<std::collections::BTreeMap<i64, Result<Value, String>>>>;

/// Workers whose answer to the node read the test sets, by worker id.
struct ScriptedNodes(NodeAnswers);

impl WorkerCaller for ScriptedNodes {
    fn get_json(
        &self,
        worker_id: i64,
        _path: String,
        _query: Vec<(String, String)>,
        _timeout: Duration,
    ) -> WorkerJsonFuture {
        let answer = self.0.lock().unwrap()[&worker_id].clone();
        Box::pin(async move { answer })
    }
    fn restart_copy(
        &self,
        _worker_id: i64,
        _slug: String,
        _instance: i64,
        _proxy_id: Option<i64>,
    ) -> WorkerRestartFuture {
        Box::pin(async { Ok(()) })
    }
}

/// box-a and box-b both run a Mysterium node, and the account also has 0xcc online.
async fn two_node_boxes() -> (TempDir, ServerStore, ServerJobs, NodeAnswers) {
    let (dir, store) = open_temp_store();
    store.save_deployment("mysterium", "running", "{}").unwrap();
    store.set_config("mysterium_email", "s@b.c").unwrap();
    store.set_config("mysterium_password", "pw").unwrap();
    store
        .with_connection(|c| {
            c.execute_batch(
                r#"INSERT INTO workers (id, name, client_id, url, status, containers, system_info, last_heartbeat)
                   VALUES (1, 'box-a', 'cid-1', 'http://box1', 'online',
                           '[{"slug":"mysterium","status":"running"}]', '{}', '2099-01-01 00:00:00'),
                          (2, 'box-b', 'cid-2', 'http://box2', 'online',
                           '[{"slug":"mysterium","status":"running"}]', '{}', '2099-01-01 00:00:00'),
                          (3, 'box-off', 'cid-3', 'http://box3', 'offline',
                           '[]', '{}', '2020-01-01 00:00:00');
                   INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency, updated_at)
                   VALUES ('other', '0xcc', 1.0, 1.0, 0.0, 'X', datetime('now'));"#,
            )
        })
        .unwrap();
    let online = json!({"nodes": [
        {"identity": "0xaa", "nodeStatus": {"online": true}},
        {"identity": "0xbb", "nodeStatus": {"online": true}},
        {"identity": "0xcc", "nodeStatus": {"online": true}}
    ]});
    let base = spawn_http(
        Router::new()
            .route(
                "/auth/login",
                post(|| async { Json(json!({"accessToken": "tok"})) }),
            )
            .route("/node", get(move || async move { Json(online) })),
    )
    .await;
    let jobs = make_jobs(
        store.clone(),
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new().with_base("mysterium", &base),
        None,
    );
    let answers: NodeAnswers = Arc::new(Mutex::new(
        [(1, Ok(node_read("0xAA"))), (2, Ok(node_read("0xbb")))].into(),
    ));
    let _ = jobs
        .worker_caller
        .set(Arc::new(ScriptedNodes(answers.clone())));
    (dir, store, jobs, answers)
}

fn node_read(node: &str) -> Value {
    json!({"nodes": [{"slug": "mysterium", "node": node, "balance": 1.0, "lifetime": 2.0}]})
}

fn mysterium_notice(jobs: &ServerJobs) -> String {
    jobs.fleet
        .collector_alerts_snapshot()
        .into_iter()
        .filter(|a| a.platform == "mysterium")
        .map(|a| a.error)
        .collect()
}

#[tokio::test]
async fn a_missed_node_names_the_worker_that_read_it_last() {
    let (_dir, _store, jobs, answers) = two_node_boxes().await;

    // Every online worker has reported since the start, so the notice about 0xcc does not wait;
    // the offline one does not hold it back, and another platform's node is not a known one.
    run_collect(&jobs, None).await;
    let text = mysterium_notice(&jobs);
    assert!(text.contains("ran on no CashPilotClub worker"), "{text}");
    assert!(text.contains("0xcc") && !text.contains("0xbb"), "{text}");

    answers
        .lock()
        .unwrap()
        .insert(2, Err("Worker communication failed".into()));
    run_collect(&jobs, None).await;
    let text = mysterium_notice(&jobs);
    assert!(
        text.contains("couldn't reach worker box-b to read node 0xbb"),
        "{text}"
    );

    answers.lock().unwrap().insert(2, Ok(json!({"nodes": []})));
    run_collect(&jobs, None).await;
    let text = mysterium_notice(&jobs);
    assert!(
        text.contains("No worker reported node 0xbb this time, last read on box-b"),
        "{text}"
    );
    assert!(!text.contains("couldn't reach"), "{text}");
}

#[tokio::test]
async fn the_settling_hold_lasts_until_a_collection_reaches_its_collectors() {
    let (_dir, store, jobs, _answers) = two_node_boxes().await;
    let sql = |text: &str| store.with_connection(|c| c.execute_batch(text)).unwrap();
    // box-b has not reported since this server started.
    sql("UPDATE workers SET last_heartbeat = '2020-01-01 00:00:00' WHERE id = 2");

    sql("ALTER TABLE deployments RENAME TO deployments_away");
    assert_eq!(run_collect(&jobs, None).await, Outcome::Failed);
    sql("ALTER TABLE deployments_away RENAME TO deployments");

    run_collect(&jobs, None).await;
    assert_eq!(
        mysterium_notice(&jobs),
        "",
        "the retry after a run that read nothing still waits for box-b"
    );

    run_collect(&jobs, None).await;
    let text = mysterium_notice(&jobs);
    assert!(text.contains("ran on no CashPilotClub worker"), "{text}");
}
