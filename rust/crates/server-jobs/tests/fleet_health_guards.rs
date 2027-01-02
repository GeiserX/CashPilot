//! Targeted guard tests for fleet and health jobs:
//! - Fleet and service-health guardrails (unmanaged/held/unfiltered restarts, conditional offline mark,
//!   30-minute down grace, incomplete inventory, account-disabled suppression, 6h offline push
//!   floor, quiet hours, unjudged proxied worker preservation)
//! - Conditional stale-worker purge under concurrent enrollment
//! - Unbound worker caller failure, account-disabled setters, scoped missing-alert clearing,
//!   and RFC 2047 ntfy title encoding.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings};
use cashpilot_notifications::Preferences;
use cashpilot_scheduler::Outcome;
use cashpilot_scheduler_runtime::Jobs;
use cashpilot_server_jobs::{
    NotifyConfig, ServerJobs, WorkerCaller, WorkerJsonFuture, WorkerRestartFuture,
    jobs::{
        health_check::run_health_check_at, stale_workers::run_stale_workers_at,
        windowed_signals::run_windowed_signals_at,
    },
    notify::encode_ntfy_title,
};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rusqlite::params;
use rustls::ServerConfig;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

struct TlsWebhook {
    base_url: String,
    ca_pem: String,
    hits: Arc<AtomicUsize>,
}

async fn spawn_tls_webhook(hang: bool) -> TlsWebhook {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let ca_pem = cert.cert.pem();
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
    #[allow(deprecated)]
    let tls_cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let hits = hits_bg.clone();
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(tcp).await else {
                    return;
                };
                let svc = service_fn(move |_req: Request<Incoming>| {
                    let hits = hits.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if hang {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                        Ok::<_, hyper::Error>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .body(http_body_util::Full::new(bytes::Bytes::from_static(b"{}")))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    TlsWebhook {
        base_url: format!("https://localhost:{port}"),
        ca_pem,
        hits,
    }
}

fn open_jobs(
    dir: &std::path::Path,
    client: HttpClient,
    notify: NotifyConfig,
) -> (ServerStore, ServerJobs) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let jobs = ServerJobs::new(store.clone(), settings, client, EndpointOverrides::new())
        .with_notify(notify);
    (store, jobs)
}

fn fixed_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap()
}

#[allow(clippy::too_many_arguments)]
fn insert_worker(
    store: &ServerStore,
    cid: &str,
    name: &str,
    status: &str,
    last_hb: &str,
    containers: &str,
    sys_info: &str,
    api_key_enc: Option<&str>,
) -> i64 {
    let enc_key = api_key_enc.map(|raw| {
        if raw.starts_with("enc:") {
            raw.to_owned()
        } else {
            store.fernet().encrypt_value(raw).unwrap()
        }
    });
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (name, url, client_id, status, last_heartbeat, containers, apps, system_info, api_key_enc)
                 VALUES (?1, '', ?2, ?3, ?4, ?5, '[]', ?6, ?7)",
                params![name, cid, status, last_hb, containers, sys_info, enc_key],
            )?;
            Ok::<i64, rusqlite::Error>(c.last_insert_rowid())
        })
        .unwrap()
}

type RestartRecord = (i64, String, i64, Option<i64>);

struct MockCaller {
    logs_resp: Mutex<Value>,
    restarts: Mutex<Vec<RestartRecord>>,
}

impl WorkerCaller for MockCaller {
    fn get_json(
        &self,
        _worker_id: i64,
        _path: String,
        _query: Vec<(String, String)>,
        _timeout: Duration,
    ) -> WorkerJsonFuture {
        let val = self.logs_resp.lock().unwrap().clone();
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
        Box::pin(async { Ok(()) })
    }
}

fn proxybase_restart_logs(jobs: &ServerJobs) -> String {
    let pb = jobs.catalog.get("proxybase").expect("proxybase in catalog");
    let sig = pb.data()["docker"]["health_signals"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["restart"] == json!(true)))
        .expect("proxybase restart signal");
    let pat = sig["pattern"].as_str().unwrap();
    let min_m = sig["min_matches"].as_i64().unwrap_or(1).max(1) as usize;
    let line = pat.replace(".*", " ").replace("\\s+", " ");
    vec![line; min_m + 1].join("\n")
}

/// Windowed-signal restart guards:
/// - Unmanaged containers (`deployed_by = "cashpilot"`, `"external"`, `""`) are NEVER restarted.
/// - Held proxied copies (`held: true`) are NEVER restarted.
/// - Unfiltered logs from an old worker (`filtered: false`) are ignored.
/// - Missing `worker_caller` returns `Outcome::Failed`.
#[tokio::test]
async fn windowed_signals_guards_unmanaged_held_unfiltered_and_missing_caller() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = fixed_now();
    let t0 = now.timestamp() as f64;
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();

    // Missing worker_caller returns Outcome::Failed.
    assert_eq!(run_windowed_signals_at(&jobs, t0).await, Outcome::Failed);

    let fake_logs = proxybase_restart_logs(&jobs);
    let mock = Arc::new(MockCaller {
        logs_resp: Mutex::new(json!({"filtered": true, "logs": fake_logs})),
        restarts: Mutex::new(Vec::new()),
    });
    let _ = jobs.worker_caller.set(mock.clone());

    // Unmanaged direct containers ("cashpilot", "external", "") and held proxied copy must never restart.
    let containers = json!([
        {"slug": "proxybase", "name": "cashpilot-proxybase", "status": "running", "deployed_by": "cashpilot", "instance": 1},
        {"slug": "proxybase", "name": "cashpilot-proxybase-2", "status": "running", "deployed_by": "external", "instance": 2},
        {"slug": "proxybase", "name": "cashpilot-proxybase-3", "status": "running", "deployed_by": "", "instance": 3}
    ])
    .to_string();
    let sys_info = json!({
        "docker_available": true,
        "routes_read": true,
        "proxied": [
            {"slug": "proxybase", "proxy_id": 7, "status": "running", "held": true}
        ]
    })
    .to_string();
    let wid = insert_worker(
        &store,
        "cid-guard-ws",
        "worker",
        "online",
        &hb,
        &containers,
        &sys_info,
        Some("k"),
    );

    assert_eq!(run_windowed_signals_at(&jobs, t0).await, Outcome::Success);
    assert!(
        mock.restarts.lock().unwrap().is_empty(),
        "unmanaged containers and held proxied copies must NEVER be restarted"
    );

    // Managed copy (`deployed_by = "direct"`) with unfiltered logs (`filtered: false`) -> NO restart, NO hints.
    let managed_containers = json!([
        {"slug": "proxybase", "name": "cashpilot-proxybase", "status": "running", "deployed_by": "direct", "instance": 1}
    ])
    .to_string();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET containers = ?1 WHERE id = ?2",
                params![managed_containers, wid],
            )
        })
        .unwrap();
    *mock.logs_resp.lock().unwrap() = json!({"filtered": false, "logs": fake_logs});
    assert_eq!(
        run_windowed_signals_at(&jobs, t0 + 10.0).await,
        Outcome::Success
    );
    assert!(
        mock.restarts.lock().unwrap().is_empty(),
        "unfiltered logs from an old worker must NOT trigger restart"
    );
    assert!(
        jobs.fleet
            .windowed_hints_for("proxybase", wid, 1)
            .is_empty(),
        "unfiltered logs must NOT populate windowed hints"
    );

    // Control: with `filtered: true` and `deployed_by = "direct"`, it DOES restart.
    *mock.logs_resp.lock().unwrap() = json!({"filtered": true, "logs": fake_logs});
    assert_eq!(
        run_windowed_signals_at(&jobs, t0 + 20.0).await,
        Outcome::Success
    );
    assert_eq!(mock.restarts.lock().unwrap().len(), 1);
}

/// Conditional offline mark, concurrent enrollment preservation, 6h push floor, and quiet hours.
#[tokio::test]
async fn stale_workers_guards_conditional_offline_concurrent_enroll_push_floor_and_quiet_hours() {
    let dir = tempfile::tempdir().unwrap();
    let tls = spawn_tls_webhook(false).await;
    let client =
        HttpClient::with_extra_pem_ca(Duration::from_secs(5), tls.ca_pem.as_bytes()).unwrap();
    let notify = NotifyConfig::default().with_webhook(format!("{}/hook", tls.base_url));
    let (store, jobs) = open_jobs(dir.path(), client, notify);
    let now = fixed_now();

    // `mark_worker_offline_if_unchanged` refuses when a newer heartbeat arrived.
    let old_hb = (now - ChronoDuration::seconds(300))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let fresh_hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let w_race = insert_worker(
        &store,
        "cid-race",
        "race-box",
        "online",
        &fresh_hb,
        "[]",
        r#"{"docker_available":true}"#,
        Some("k"),
    );
    assert!(
        !store
            .mark_worker_offline_if_unchanged(w_race, &old_hb)
            .unwrap(),
        "stale expected_heartbeat must NOT mark a freshly heartbeated worker offline"
    );
    let status: String = store
        .with_connection(|c| {
            c.query_row("SELECT status FROM workers WHERE id = ?1", [w_race], |r| {
                r.get(0)
            })
        })
        .unwrap();
    assert_eq!(status, "online");

    // Worker enrols (gets api_key_enc) while sweep holds stale snapshot -> conditional delete preserves it.
    let ancient_hb = (now - ChronoDuration::hours(2))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let w_enrolling = insert_worker(
        &store,
        "cid-enroll-race",
        "enroll-box",
        "offline",
        &ancient_hb,
        "[]",
        r#"{"docker_available":true}"#,
        None,
    );
    // Simulate enrollment arriving before the conditional SQL delete executes:
    let enc = store.fernet().encrypt_value("new-worker-key").unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET api_key_enc = ?1, status = 'online', last_heartbeat = ?2 WHERE id = ?3",
                params![enc, fresh_hb, w_enrolling],
            )
        })
        .unwrap();
    assert!(
        !store
            .delete_stale_unenrolled_worker_tx(w_enrolling, &ancient_hb)
            .unwrap(),
        "worker that enrolled before delete must survive"
    );
    let exists: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM workers WHERE id = ?1",
                [w_enrolling],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(exists, 1);

    // Clear earlier workers before testing 6-hour offline push floor on floor-box alone:
    store
        .with_connection(|c| c.execute("DELETE FROM workers", []))
        .unwrap();
    // 6-hour offline push limit prevents a second push inside 6h even after alert row is cleared.
    let w_floor = insert_worker(
        &store,
        "cid-floor",
        "floor-box",
        "online",
        &old_hb,
        "[]",
        r#"{"docker_available":true}"#,
        Some("k"),
    );
    let mono0 = Instant::now();
    assert_eq!(
        run_stale_workers_at(&jobs, now, mono0).await,
        Outcome::Success
    );
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
    assert_eq!(tls.hits.load(Ordering::SeqCst), 1);

    // Clear the DB alert row and mark worker online+stale again inside the 6h floor:
    store
        .with_connection(|c| {
            c.execute("DELETE FROM alerts WHERE kind = 'worker'", [])?;
            c.execute(
                "UPDATE workers SET status = 'online' WHERE id = ?1",
                [w_floor],
            )
        })
        .unwrap();
    assert_eq!(
        run_stale_workers_at(
            &jobs,
            now + ChronoDuration::minutes(10),
            mono0 + Duration::from_secs(600)
        )
        .await,
        Outcome::Success
    );
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
    assert_eq!(
        tls.hits.load(Ordering::SeqCst),
        1,
        "6-hour offline push floor must suppress a second push inside 6h"
    );

    // Quiet hours with let_through="none" suppress offline worker pushes (22:30 UTC inside 21:00-09:00).
    let quiet_prefs = Preferences::load(Some(
        r#"{"quiet":{"on":true,"from":"21:00","to":"09:00","let_through":"none"}}"#,
    ));
    jobs.fleet.set_notification_prefs(quiet_prefs);
    let night = Utc.with_ymd_and_hms(2026, 6, 15, 22, 30, 0).unwrap();
    let night_old_hb = (night - ChronoDuration::seconds(300))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    insert_worker(
        &store,
        "cid-quiet",
        "quiet-box",
        "online",
        &night_old_hb,
        "[]",
        r#"{"docker_available":true}"#,
        Some("k"),
    );
    let hits_before_quiet = tls.hits.load(Ordering::SeqCst);
    assert_eq!(
        run_stale_workers_at(&jobs, night, mono0).await,
        Outcome::Success
    );
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
    assert_eq!(
        tls.hits.load(Ordering::SeqCst),
        hits_before_quiet,
        "quiet hours must suppress non-urgent offline worker push"
    );
}

/// Container down grace, incomplete inventory, account-disabled suppression, unjudged proxied copy,
/// scoped missing-alert clearing, and RFC 2047 ntfy title encoding.
#[tokio::test]
async fn health_check_guards_grace_incomplete_disabled_unjudged_scoped_missing_and_ntfy_title() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let deployed_old = (now - ChronoDuration::hours(2))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    // Down grace = 30 min: container exited 15 min ago must NOT alert.
    let down_15m = (now - ChronoDuration::minutes(15)).to_rfc3339();
    // Container with account_disabled fatal must suppress container alert even after 35 min.
    let down_35m = (now - ChronoDuration::minutes(35)).to_rfc3339();
    let containers = json!([
        {"slug": "honeygain", "name": "cashpilot-honeygain", "status": "exited", "deployed_by": "worker", "instance": 1, "finished_at": down_15m, "exit_code": 1},
        {"slug": "pawns", "name": "cashpilot-pawns", "status": "exited", "deployed_by": "worker", "instance": 1, "finished_at": down_35m, "fatal": "account_disabled", "fatal_at": down_35m},
        {"slug": "pawns", "name": "cashpilot-pawns-2", "status": "exited", "deployed_by": "worker", "instance": 2, "finished_at": down_35m, "exit_code": 1}
    ])
    .to_string();
    // Worker reports `containers_listed: false` -> incomplete inventory.
    let partial_info = json!({
        "docker_available": true,
        "containers_listed": false,
        "proxied_listed": true,
        "routes_read": true,
        "features": ["proxy_tunnel"],
        "proxied": []
    })
    .to_string();
    let w1 = insert_worker(
        &store,
        "cid-hc-g1",
        "box-a",
        "online",
        &hb,
        &containers,
        &partial_info,
        Some("k"),
    );

    // Seed a deployment absent from heartbeat (should NOT be marked missing while inventory is incomplete).
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, deployed_at, status) VALUES ('packetstream', 'c1', ?1, 'running')",
                [&deployed_old],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('packetstream', ?1, '', ?2)",
                params![w1, &deployed_old],
            )
        })
        .unwrap();

    assert_eq!(run_health_check_at(&jobs, now).await, Outcome::Success);
    assert!(
        store
            .list_alerts_by_kind("container", 10)
            .unwrap()
            .is_empty(),
        "15-min down container (< 30m grace) and account_disabled container must NOT raise container alert"
    );
    assert_eq!(
        store
            .list_alerts_by_kind("account_disabled", 10)
            .unwrap()
            .len(),
        1,
        "pawns must raise account_disabled alert"
    );
    assert!(
        store.list_alerts_by_kind("missing", 10).unwrap().is_empty(),
        "incomplete inventory must NOT raise missing alerts"
    );
    let missing_events: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM health_events WHERE detail = 'missing from heartbeat'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        missing_events, 0,
        "incomplete inventory must NOT record 'missing from heartbeat' health events"
    );

    // Proxied alert is NOT cleared while worker cannot be judged (`proxied_listed: false`).
    let def_enc = store
        .fernet()
        .encrypt_value(r#"{"name":"p-guard"}"#)
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (9, ?1, '{}')",
                [&def_enc],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, created_at) VALUES (9, ?1, 'earnapp', 0, ?2)",
                params![w1, &deployed_old],
            )?;
            c.execute(
                "INSERT INTO alerts (kind, subject, message, created_at) VALUES ('proxied', ?1, 'down', ?2)",
                params![format!("cashpilot-earnapp-p9@{w1}"), now.to_rfc3339()],
            )
        })
        .unwrap();
    let unjudged_info = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": false,
        "routes_read": true,
        "features": ["proxy_tunnel"],
        "proxied": []
    })
    .to_string();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET system_info = ?1 WHERE id = ?2",
                params![unjudged_info, w1],
            )
        })
        .unwrap();
    assert_eq!(
        run_health_check_at(&jobs, now + ChronoDuration::minutes(40)).await,
        Outcome::Success
    );
    assert_eq!(
        store.list_alerts_by_kind("proxied", 10).unwrap().len(),
        1,
        "proxied alert must NOT be cleared while its worker cannot be judged"
    );

    // Scoped missing-alert clearing: box-a recovers while box-b is newly missing -> box-a alert clears.
    let complete_info = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "routes_read": true,
        "features": ["proxy_tunnel"],
        "proxied": []
    })
    .to_string();
    let w2 = insert_worker(
        &store,
        "cid-hc-g2",
        "box-b",
        "online",
        &hb,
        r#"[{"slug":"packetstream","name":"cashpilot-packetstream","status":"running","deployed_by":"worker","instance":1}]"#,
        &complete_info,
        Some("k"),
    );
    store
        .with_connection(|c| {
            c.execute("UPDATE workers SET system_info = ?1, containers = '[]' WHERE id = ?2", params![complete_info, w1])?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('packetstream', ?1, '', ?2)",
                params![w2, &deployed_old],
            )
        })
        .unwrap();
    // Seed missing on box-a at t0, trigger alert at t0 + 35m:
    let t_m0 = now + ChronoDuration::hours(2);
    assert_eq!(run_health_check_at(&jobs, t_m0).await, Outcome::Success);
    let t_m1 = t_m0 + ChronoDuration::minutes(35);
    assert_eq!(run_health_check_at(&jobs, t_m1).await, Outcome::Success);
    assert_eq!(store.list_alerts_by_kind("missing", 10).unwrap().len(), 1);

    // Now box-a recovers packetstream, while box-b just lost it (0 min elapsed on box-b):
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET containers = ?1 WHERE id = ?2",
                params![r#"[{"slug":"packetstream","name":"cashpilot-packetstream","status":"running","deployed_by":"worker","instance":1}]"#, w1],
            )?;
            c.execute("UPDATE workers SET containers = '[]' WHERE id = ?1", [w2])
        })
        .unwrap();
    let t_m2 = t_m1 + ChronoDuration::minutes(5);
    assert_eq!(run_health_check_at(&jobs, t_m2).await, Outcome::Success);
    assert!(
        store.list_alerts_by_kind("missing", 10).unwrap().is_empty(),
        "recovering box-a must clear box-a's missing alert even while box-b is newly missing"
    );

    // FleetHealthState setters work cleanly.
    jobs.fleet.record_collected_ok(vec!["earnapp".to_owned()]);
    jobs.fleet.record_balance_read("earnapp", now);
    jobs.fleet
        .set_collector_says_disabled("repocket", Some(now));
    {
        let g = jobs.fleet.inner.lock().unwrap();
        assert!(g.collected_ok_last_run.contains("earnapp"));
        assert_eq!(g.balance_reads.get("earnapp"), Some(&now));
        assert!(g.collector_says_disabled.contains_key("repocket"));
    }
    jobs.fleet.clear_collector_says_disabled("repocket");
    assert!(
        !jobs
            .fleet
            .inner
            .lock()
            .unwrap()
            .collector_says_disabled
            .contains_key("repocket")
    );

    // Non-ASCII ntfy titles are RFC 2047 UTF-8 Base64 encoded.
    assert_eq!(encode_ntfy_title("Worker offline"), "Worker offline");
    let encoded = encode_ntfy_title("Alerta: «ó»");
    assert!(encoded.is_ascii());
    assert!(encoded.starts_with("=?utf-8?B?") && encoded.ends_with("?="));
}

#[tokio::test]
async fn everywhere_missing_alert_clears_on_recovery_and_pushes_second_alert_for_returning_box() {
    let dir = tempfile::tempdir().unwrap();
    let push_mock = spawn_tls_webhook(false).await;
    let client =
        HttpClient::with_extra_pem_ca(Duration::from_secs(5), push_mock.ca_pem.as_bytes()).unwrap();
    let (store, jobs) = open_jobs(
        dir.path(),
        client,
        NotifyConfig::default().with_ntfy(&push_mock.base_url),
    );

    let t0 = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    let dep_at = "2026-06-15 10:00:00";
    let inv_json = json!({"docker_available": true, "containers_listed": true, "proxied_listed": true, "proxied": []}).to_string();
    let blob = store.fernet().encrypt_value("{}").unwrap();
    let (wa, wb): (i64, i64) = store
        .with_connection(|c| -> rusqlite::Result<(i64, i64)> {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, system_info, containers) VALUES ('cid-a', 'box-a', '', 'online', ?1, '[]')",
                params![inv_json],
            )?;
            let a = c.last_insert_rowid();
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, system_info, containers) VALUES ('cid-b', 'box-b', '', 'offline', ?1, '[]')",
                params![inv_json],
            )?;
            let b = c.last_insert_rowid();
            c.execute(
                "INSERT INTO deployments (slug, container_id, deployed_at, status) VALUES ('honeygain', '', ?1, 'managed')",
                params![dep_at],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('honeygain', ?1, ?2, ?3)",
                params![a, blob, dep_at],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES ('honeygain', ?1, ?2, ?3)",
                params![b, blob, dep_at],
            )?;
            Ok((a, b))
        })
        .unwrap();

    // 1. Box A online & missing, Box B offline -> "everywhere" missing alert after 30 min grace (push #1).
    assert_eq!(run_health_check_at(&jobs, t0).await, Outcome::Success);
    assert_eq!(
        run_health_check_at(&jobs, t0 + ChronoDuration::minutes(35)).await,
        Outcome::Success
    );
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
    assert_eq!(
        push_mock.hits.load(Ordering::SeqCst),
        1,
        "first everywhere missing alert must send push #1"
    );

    // 2. Box A recovers (runs honeygain) while Box B returns online WITHOUT honeygain.
    let running_hg = json!([{"slug": "honeygain", "name": "cashpilot-honeygain", "status": "running", "deployed_by": "direct"}]).to_string();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "UPDATE workers SET containers = ?1 WHERE id = ?2",
                params![running_hg, wa],
            )?;
            c.execute(
                "UPDATE workers SET status = 'online', containers = '[]' WHERE id = ?1",
                params![wb],
            )?;
            Ok(())
        })
        .unwrap();

    // Sweep clears the old everywhere alert (A recovered) and starts grace for B.
    let t2 = t0 + ChronoDuration::minutes(40);
    assert_eq!(run_health_check_at(&jobs, t2).await, Outcome::Success);
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
    // After 35 min grace for B -> B alerts and sends push #2!
    assert_eq!(
        run_health_check_at(&jobs, t2 + ChronoDuration::minutes(35)).await,
        Outcome::Success
    );
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
    assert_eq!(
        push_mock.hits.load(Ordering::SeqCst),
        2,
        "recovering box A must clear everywhere alert so box B sends push #2"
    );
}

#[tokio::test]
async fn stale_worker_purge_enforces_status_key_heartbeat_timing_activity_and_retires_identities() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    let old_2h = (now - ChronoDuration::hours(2))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let old_15m = (now - ChronoDuration::minutes(15))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let key_enc = store.fernet().encrypt_value("worker-secret-key").unwrap();
    let spec_enc = store
        .fernet()
        .encrypt_value(&json!({"instance": 1, "env": {"UUID": "dev-uuid-12345678"}}).to_string())
        .unwrap();

    let (w_enrolled, w_recent_off, w_purge, w_hb_race): (i64, i64, i64, i64) = store
        .with_connection(|c| -> rusqlite::Result<(i64, i64, i64, i64)> {
            // 1. Offline 2h WITH api_key_enc -> enrolled, must NEVER be purged.
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, last_heartbeat, api_key_enc)
                 VALUES ('cid-enrolled', 'enrolled', '', 'offline', ?1, ?2)",
                params![old_2h, key_enc],
            )?;
            let w1 = c.last_insert_rowid();
            // 2. Offline 15 min, unenrolled -> under 1h purge threshold, must NOT be purged.
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, last_heartbeat)
                 VALUES ('cid-15m', 'off-15m', '', 'offline', ?1)",
                params![old_15m],
            )?;
            let w2 = c.last_insert_rowid();
            // 3. Offline 2h, unenrolled -> MUST be purged, activity rows deleted, deploy spec identity retired.
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, last_heartbeat)
                 VALUES ('cid-purge', 'off-2h', '', 'offline', ?1)",
                params![old_2h],
            )?;
            let w3 = c.last_insert_rowid();
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                 VALUES ('proxyrack', ?1, ?2, ?3)",
                params![w3, spec_enc, old_2h],
            )?;
            c.execute(
                "INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class)
                 VALUES (?1, 'c1', 1000, 'out', 'tcp', '1.1.1.1', 443, 'public')",
                params![w3],
            )?;
            // 4. Worker for conditional heartbeat-mismatch check.
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, last_heartbeat)
                 VALUES ('cid-race', 'race-box', '', 'offline', ?1)",
                params![old_2h],
            )?;
            let w4 = c.last_insert_rowid();
            Ok((w1, w2, w3, w4))
        })
        .unwrap();

    // Test heartbeat condition independently: expected_heartbeat != stored last_heartbeat -> NOT deleted.
    assert!(
        !store
            .delete_stale_unenrolled_worker_tx(w_hb_race, "2020-01-01 00:00:00")
            .unwrap(),
        "mismatched heartbeat must refuse conditional delete"
    );
    // Test key condition independently on store: enrolled worker refuses conditional delete.
    assert!(
        !store
            .delete_stale_unenrolled_worker_tx(w_enrolled, &old_2h)
            .unwrap(),
        "enrolled worker must refuse conditional delete"
    );
    // Remove w_hb_race via online status flip so the sweep checks status condition too.
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET status = 'online' WHERE id = ?1",
                params![w_hb_race],
            )
        })
        .unwrap();
    assert!(
        !store
            .delete_stale_unenrolled_worker_tx(w_hb_race, &old_2h)
            .unwrap(),
        "online worker must refuse conditional delete"
    );

    // Run StaleWorkers job.
    assert_eq!(
        run_stale_workers_at(&jobs, now, Instant::now()).await,
        Outcome::Success
    );

    let exists = |wid: i64| -> bool {
        store
            .with_connection(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workers WHERE id = ?1)",
                    params![wid],
                    |r| r.get::<_, i64>(0),
                )
            })
            .unwrap()
            == 1
    };
    assert!(exists(w_enrolled), "enrolled offline worker must survive");
    assert!(exists(w_recent_off), "10-min offline worker must survive");
    assert!(
        !exists(w_purge),
        "2h offline unenrolled worker must be purged"
    );

    let raw_left: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM activity_dest_raw WHERE worker_id = ?1",
                params![w_purge],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(raw_left, 0, "purged worker's activity rows must be removed");

    let retired_ids: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM device_identities WHERE slug = 'proxyrack' AND worker_id = ?1 AND status = 'retired'",
                params![w_purge],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        retired_ids, 1,
        "pre-ledger deploy spec identity must be preserved as retired on purge"
    );
}

#[tokio::test]
async fn proxied_auto_restart_waits_for_shared_copy_lock_and_504_records_only_direct() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());

    let wid: i64 = store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, system_info, containers)
                 VALUES ('cid-lock', 'lock-box', '', 'online', ?1, ?2)",
                params![
                    json!({
                        "docker_available": true,
                        "containers_listed": true,
                        "proxied_listed": true,
                        "proxied": [{
                            "proxy_id": 42,
                            "slug": "proxybase",
                            "status": "running",
                            "held": false
                        }]
                    })
                    .to_string(),
                    json!([{
                        "slug": "proxybase",
                        "name": "cashpilot-proxybase",
                        "status": "running",
                        "deployed_by": "direct",
                        "instance": 1
                    }])
                    .to_string(),
                ],
            )?;
            Ok::<_, rusqlite::Error>(c.last_insert_rowid())
        })
        .unwrap();

    // Caller returns a restart-triggering log signal and returns Err(504) on restart_copy.
    let fake_logs = proxybase_restart_logs(&jobs);
    let restart_calls = Arc::new(AtomicUsize::new(0));
    let restart_calls_c = restart_calls.clone();
    struct Lock504Caller {
        calls: Arc<AtomicUsize>,
        logs: String,
    }
    impl WorkerCaller for Lock504Caller {
        fn get_json(
            &self,
            _worker_id: i64,
            _path: String,
            _query: Vec<(String, String)>,
            _timeout: Duration,
        ) -> WorkerJsonFuture {
            let logs = self.logs.clone();
            Box::pin(async move {
                Ok(json!({
                    "filtered": true,
                    "logs": logs
                }))
            })
        }
        fn restart_copy(
            &self,
            _worker_id: i64,
            _slug: String,
            _instance: i64,
            _proxy_id: Option<i64>,
        ) -> WorkerRestartFuture {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(504) })
        }
    }
    let _ = jobs.worker_caller.set(Arc::new(Lock504Caller {
        calls: restart_calls_c,
        logs: fake_logs,
    }));

    // Hold the shared proxied copy lock; WindowedSignals must wait before calling proxied restart.
    let held = cashpilot_server_jobs::fleet_state::proxied_copy_lock(42, wid, "proxybase")
        .lock_owned()
        .await;
    let jobs_bg = jobs.clone();
    let sweep =
        tokio::spawn(async move { run_windowed_signals_at(&jobs_bg, 1_750_000_000.0).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Direct copy may have already restarted (1 call), but proxied copy MUST still be blocked on the lock.
    let calls_while_held = restart_calls.load(Ordering::SeqCst);
    assert!(
        calls_while_held <= 1,
        "proxied restart must wait while shared proxied_copy_lock is held (got {calls_while_held} calls)"
    );
    drop(held);
    assert_eq!(sweep.await.unwrap(), Outcome::Success);
    assert_eq!(
        restart_calls.load(Ordering::SeqCst),
        2,
        "both direct and proxied copies must restart once lock is released"
    );

    // 504 must record a `restart` health event for direct copies ONLY, never for proxied copies.
    let direct_events: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM health_events WHERE slug = 'proxybase' AND event = 'restart' AND instance = 1",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    let proxied_events: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM health_events WHERE slug = 'proxybase' AND event = 'restart' AND instance >= 1000",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        direct_events, 1,
        "direct 504 must record restart health event"
    );
    assert_eq!(
        proxied_events, 0,
        "proxied 504 must not record restart health event"
    );
}

#[tokio::test]
async fn health_check_rewords_spanish_reasons_handles_read_errors_on_failure_and_dedupes_proxied() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    let exited_40m = (now - ChronoDuration::minutes(40)).to_rfc3339();
    store.set_config("_background_locale", "es").unwrap();
    jobs.step(cashpilot_scheduler_runtime::Step::Startup(
        cashpilot_scheduler::StartupStep::RestoreLocale,
    ))
    .await
    .unwrap();

    // 1. Container with restart_policy = "on-failure" exited 40 min ago + Spanish held_reason wire.
    //    Also a non-text container_id in deployments must NOT break Docker/container checks.
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (client_id, name, url, status, system_info, containers)
                 VALUES ('cid-es', 'es-box', '', 'online', ?1, ?2)",
                params![
                    json!({
                        "docker_available": false,
                        "containers_listed": true,
                        "proxied_listed": true,
                        "proxied": [{
                            "proxy_id": 5,
                            "service": "honeygain",
                            "status": "running",
                            "held": false,
                            "tunnel_status": "running"
                        }]
                    })
                    .to_string(),
                    json!([{
                        "slug": "honeygain",
                        "name": "cashpilot-honeygain",
                        "status": "exited",
                        "exit_code": 1,
                        "finished_at": exited_40m,
                        "restart_policy": "on-failure",
                        "deployed_by": "direct",
                        "held": "English fence text",
                        "held_reason": {"code": "reason.fence.incomplete", "params": {}}
                    }])
                    .to_string(),
                ],
            )?;
            let wid = c.last_insert_rowid();
            // Insert a BLOB in deployments.container_id to prove lean column read ignores it.
            c.execute(
                "INSERT INTO deployments (slug, container_id, deployed_at, status) VALUES ('honeygain', X'DEADBEEF', '2026-06-15 00:00:00', 'managed')",
                [],
            )?;
            let def = store
                .fernet()
                .encrypt_value(&json!({"name": "p5", "kind": "http", "host": "10.0.0.5", "port": 8080}).to_string())
                .unwrap();
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (5, ?1, '{}')",
                params![def],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (5, ?1, 'honeygain')",
                params![wid],
            )?;
            Ok(())
        })
        .unwrap();

    // First sweep starts container-down & Docker grace timers; second sweep after 35 min raises alerts.
    assert_eq!(run_health_check_at(&jobs, now).await, Outcome::Success);
    assert_eq!(
        run_health_check_at(&jobs, now + ChronoDuration::minutes(35)).await,
        Outcome::Success
    );

    let container_alerts = store.list_alerts_by_kind("container", 10).unwrap();
    assert_eq!(
        container_alerts.len(),
        1,
        "exited container with restart_policy=on-failure must alert after 30 min"
    );
    let docker_alerts = store.list_alerts_by_kind("docker", 10).unwrap();
    assert_eq!(
        docker_alerts.len(),
        1,
        "Docker alert must still fire despite non-text deployments.container_id"
    );
    // Proxied copy matched via `service` field so zero proxied fault alerts.
    let proxied_alerts = store.list_alerts_by_kind("proxied", 10).unwrap();
    assert!(
        proxied_alerts.is_empty(),
        "proxied copy reported with `service` field must not raise missing alert"
    );

    // 2. Dropping `deployments` makes health_check return Outcome::Failed while STILL running Docker check.
    store
        .with_connection(|c| c.execute_batch("DROP TABLE deployments;"))
        .unwrap();
    assert_eq!(
        run_health_check_at(&jobs, now + ChronoDuration::minutes(40)).await,
        Outcome::Failed,
        "deployments read error must return Outcome::Failed"
    );
}

#[tokio::test]
async fn shutdown_drains_pushes_ntfy_encodes_title_link_error_preserves_row_and_move_renames_docker()
 {
    use cashpilot_scheduler_runtime::Jobs;
    use cashpilot_server_jobs::notify::{push_account_disabled_alert, spawn_push_alert};

    // 1. StopIpChecks drains in-flight background push, and ntfy sends RFC 2047 Title over HTTP.
    let dir = tempfile::tempdir().unwrap();
    let seen_titles: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_titles_srv = seen_titles.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let titles = seen_titles_srv.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(tcp);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let titles = titles.clone();
                    async move {
                        if let Some(t) = req.headers().get("title").and_then(|v| v.to_str().ok()) {
                            titles.lock().unwrap().push(t.to_owned());
                        }
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        Ok::<_, hyper::Error>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .body(http_body_util::Full::new(bytes::Bytes::new()))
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
    let (store, jobs) = open_jobs(
        dir.path(),
        HttpClient::new(Duration::from_secs(5)),
        NotifyConfig::default().with_ntfy(format!("http://127.0.0.1:{port}/topic")),
    );
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    let alert_id: i64 = store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO alerts (kind, subject, message) VALUES ('worker', 'cid-1', 'msg')",
                [],
            )?;
            Ok::<_, rusqlite::Error>(c.last_insert_rowid())
        })
        .unwrap();

    spawn_push_alert(
        &jobs,
        "worker",
        "cid-1",
        "Alerta: «ó»",
        "Worker offline",
        alert_id,
        None,
        now,
    );
    jobs.step(cashpilot_scheduler_runtime::Step::StopIpChecks)
        .await
        .unwrap();
    let titles = seen_titles.lock().unwrap().clone();
    assert_eq!(
        titles.len(),
        1,
        "StopIpChecks must drain in-flight background push before returning"
    );
    assert!(
        titles[0].starts_with("=?utf-8?B?") && titles[0].ends_with("?="),
        "ntfy Title header over HTTP must be RFC 2047 encoded, got: {}",
        titles[0]
    );

    // 2. rename_worker_client_id renames docker_first_seen along with streak and offline push floor.
    {
        let mut g = jobs.fleet.inner.lock().unwrap();
        g.docker_first_seen.insert("old-phone".into(), now);
    }
    jobs.fleet.rename_worker_client_id("old-phone", "new-phone");
    {
        let g = jobs.fleet.inner.lock().unwrap();
        assert!(!g.docker_first_seen.contains_key("old-phone"));
        assert_eq!(g.docker_first_seen.get("new-phone"), Some(&now));
    }

    // 3. Failed pending read keeps account_disabled_push_sent mark (never clears on DB error).
    jobs.fleet.mark_account_disabled_push_sent(999, "honeygain");
    store
        .with_connection(|c| c.execute_batch("DROP TABLE alerts;"))
        .unwrap();
    push_account_disabled_alert(&jobs, "honeygain", "title", "msg", 999, now).await;
    assert!(
        jobs.fleet.is_account_disabled_push_sent(999),
        "failed alert_push_pending read must preserve account_disabled_push_sent mark"
    );

    // 4. RetryDeviceLinks keeps pending link row when deployment_specs read fails.
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, first_at, next_at, attempts, gave_up)
                 VALUES ('proxyrack', 'dev-keep-1', 'box', '2026-06-15 11:00:00', '2026-06-15 11:30:00', 0, 0)",
                [],
            )?;
            c.execute_batch("DROP TABLE deployment_specs;")?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        cashpilot_server_jobs::jobs::retry_device_links::run_retry_device_links_at(&jobs, now)
            .await,
        Outcome::Failed
    );
    let left: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM pending_device_links WHERE device_id = 'dev-keep-1'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        left, 1,
        "failed deployment_specs read must never delete a pending device link"
    );
}

#[tokio::test]
async fn health_check_guards_account_save_failure_missing_narrowing_and_placement_error() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();

    // 1. Two boxes deploy `honeygain`; both go missing -> `everywhere` alert.
    //    When box-1 recovers, alert narrows to box-2 only (no `everywhere`, no `box-1` in text).
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, containers, system_info, last_heartbeat)
                 VALUES (1, 'cid-1', 'box-alpha', '', 'online', '[]',
                         '{\"docker_available\":true,\"containers_listed\":true}', '2026-06-15 11:59:00')",
                [],
            )?;
            c.execute(
                "INSERT INTO workers (id, client_id, name, url, status, containers, system_info, last_heartbeat)
                 VALUES (2, 'cid-2', 'box-beta', '', 'online', '[]',
                         '{\"docker_available\":true,\"containers_listed\":true}', '2026-06-15 11:59:00')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployments (slug, container_id, status, deployed_at)
                 VALUES ('honeygain', 'cid-hg', 'running', '2026-06-14 00:00:00')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                 VALUES ('honeygain', 1, '', '2026-06-14 00:00:00')",
                [],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at)
                 VALUES ('honeygain', 2, '', '2026-06-14 00:00:00')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    // Two sweeps past grace (30m) -> missing alert fires for both boxes (everywhere).
    assert_eq!(run_health_check_at(&jobs, now).await, Outcome::Success);
    assert_eq!(
        run_health_check_at(&jobs, now + chrono::Duration::minutes(35)).await,
        Outcome::Success
    );
    let initial = store.list_alerts_by_kind("missing", 10).unwrap();
    assert_eq!(initial.len(), 1);

    // Box-alpha recovers! Run 2 recovery sweeps -> missing alert must narrow to box-beta only.
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE workers SET containers = '[{\"slug\":\"honeygain\",\"status\":\"running\"}]' WHERE id = 1",
                [],
            )
        })
        .unwrap();
    assert_eq!(
        run_health_check_at(&jobs, now + chrono::Duration::minutes(40)).await,
        Outcome::Success
    );
    assert_eq!(
        run_health_check_at(&jobs, now + chrono::Duration::minutes(45)).await,
        Outcome::Success
    );
    let narrowed = store.list_alerts_by_kind("missing", 10).unwrap();
    assert_eq!(narrowed.len(), 1);
    assert!(
        narrowed[0].message.contains("deployed on box-beta")
            && narrowed[0].message.contains("still runs on box-alpha")
            && !narrowed[0].message.contains("everywhere"),
        "missing alert must narrow to box-beta while noting box-alpha still runs, got: {}",
        narrowed[0].message
    );

    // 2. Placement read error (DROP TABLE deployment_specs) returns Outcome::Failed.
    store
        .with_connection(|c| c.execute("DROP TABLE deployment_specs", []))
        .unwrap();
    assert_eq!(
        run_health_check_at(&jobs, now + chrono::Duration::minutes(50)).await,
        Outcome::Failed,
        "placement read error must make health_check return Outcome::Failed"
    );
}

#[tokio::test]
async fn windowed_signals_probe_fingerprint_matches_python_3x_non_ascii_and_floats() {
    let dir = tempfile::tempdir().unwrap();
    let (store, mut jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());

    // Exact spec verified against 3.x Python `json.dumps(spec, sort_keys=True, separators=(",", ":"))`:
    // sha256(...).hexdigest()[:16] == "84acedb7934f914d"
    let probe_spec = json!({
        "command": ["timeout", "5", "curl", "http://127.0.0.1:8080"],
        "checks": [{
            "pattern": "caf\u{00e9}",
            "means": "Caf\u{00e9} node \u{1f600} failed at 1.0",
            "min_matches": 1
        }],
        "threshold": 1.0,
        "tiny": 1e-5,
        "huge": 1e16,
        "frac": 0.25
    });
    let python_fp = "84acedb7934f914d";
    assert_eq!(
        cashpilot_server_jobs::jobs::windowed_signals::probe_fingerprint(&probe_spec),
        python_fp,
        "server probe_fingerprint must match 3.x Python/worker UTF-16 escaping and float formatting"
    );

    // Also exercise the real WindowedSignals job path end-to-end with a worker returning python_fp.
    let svc_yaml = r#"
slug: cafe-node
name: Cafe Node
category: bandwidth
status: active
description: Test probe service
docker:
  image: example/cafe:latest
  health_probe:
    command: ["timeout", "5", "curl", "http://127.0.0.1:8080"]
    checks:
      - pattern: "café"
        means: "Café node 😀 failed at 1.0"
        min_matches: 1
    threshold: 1.0
    tiny: 0.00001
    huge: 10000000000000000.0
    frac: 0.25
"#;
    let custom_catalog = cashpilot_catalog::Catalog::load_entries(
        [(
            std::path::PathBuf::from("services/bandwidth/cafe-node.yml"),
            svc_yaml.as_bytes(),
        )],
        None,
    )
    .unwrap();
    assert!(
        custom_catalog.get("cafe-node").is_some(),
        "custom catalog must load cafe-node, diagnostics: {:?}",
        custom_catalog.diagnostics()
    );
    jobs.catalog = Arc::new(custom_catalog);

    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let containers = json!([{
        "slug": "cafe-node",
        "name": "cashpilot-cafe-node",
        "status": "running",
        "deployed_by": "worker",
        "instance": 1
    }])
    .to_string();
    let wid = insert_worker(
        &store,
        "cid-cafe",
        "cafe-box",
        "online",
        &hb,
        &containers,
        r#"{"docker_available":true}"#,
        Some("enc:k"),
    );

    let caller = Arc::new(MockCaller {
        logs_resp: Mutex::new(json!({
            "probes": [{
                "slug": "cafe-node",
                "instance": 1,
                "definition": python_fp,
                "hits": [0],
                "unread": []
            }]
        })),
        restarts: Mutex::new(Vec::new()),
    });
    let _ = jobs.worker_caller.set(caller);

    let t0 = now.timestamp() as f64;
    assert_eq!(run_windowed_signals_at(&jobs, t0).await, Outcome::Success);
    let hints = jobs.fleet.windowed_hints_for("cafe-node", wid, 1);
    assert_eq!(
        hints,
        vec!["Caf\u{00e9} node \u{1f600} failed at 1.0".to_owned()],
        "WindowedSignals must accept the worker's 3.x-compatible fingerprint and surface the probe hint"
    );
}

#[tokio::test]
async fn health_check_stale_cached_renewing_from_offline_worker_clears_after_good_balance() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let fatal_at = (now - chrono::Duration::seconds(30)).to_rfc3339();

    // Online running copy reporting a recent account_disabled refusal -> renewing = true.
    let containers = json!([{
        "slug": "honeygain",
        "name": "cashpilot-honeygain",
        "status": "running",
        "deployed_by": "worker",
        "instance": 1,
        "fatal": "account_disabled",
        "fatal_at": fatal_at
    }])
    .to_string();
    let wid = insert_worker(
        &store,
        "cid-renew",
        "renew-box",
        "online",
        &hb,
        &containers,
        r#"{"docker_available":true,"containers_listed":true}"#,
        Some("enc:k"),
    );

    assert_eq!(run_health_check_at(&jobs, now).await, Outcome::Success);
    assert!(
        jobs.fleet
            .inner
            .lock()
            .unwrap()
            .account_disabled
            .contains_key("honeygain"),
        "initial recent refusal must set account_disabled"
    );

    // Control: while the worker stays online and still reports a recent refusal,
    // even a good balance reading keeps account_disabled active (renewing refusal).
    let good_read_1 = now + chrono::Duration::seconds(10);
    jobs.fleet.record_collected_ok(["honeygain".to_owned()]);
    jobs.fleet.record_balance_read("honeygain", good_read_1);
    assert_eq!(
        run_health_check_at(&jobs, good_read_1).await,
        Outcome::Success
    );
    assert!(
        jobs.fleet
            .inner
            .lock()
            .unwrap()
            .account_disabled
            .contains_key("honeygain"),
        "online copy still reporting a recent renewing refusal must keep account_disabled"
    );

    // Now the worker goes offline (excluded by collect_parsed_statuses).
    store
        .with_connection(|c| {
            c.execute("UPDATE workers SET status = 'offline' WHERE id = ?1", [wid])
        })
        .unwrap();

    // A later good balance reading must clear account_disabled instead of keeping the
    // stale cached renewing=true indefinitely.
    let good_read_2 = now + chrono::Duration::minutes(10);
    jobs.fleet.record_collected_ok(["honeygain".to_owned()]);
    jobs.fleet.record_balance_read("honeygain", good_read_2);
    assert_eq!(
        run_health_check_at(&jobs, good_read_2).await,
        Outcome::Success
    );
    assert!(
        !jobs
            .fleet
            .inner
            .lock()
            .unwrap()
            .account_disabled
            .contains_key("honeygain"),
        "stale cached renewing from an offline worker must not retain account_disabled after a good balance reading"
    );
}

#[tokio::test]
async fn retry_device_links_unreadable_deployment_spec_keeps_pending_row_and_reports_error() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let wid = insert_worker(
        &store,
        "cid-spec",
        "spec-box",
        "online",
        &hb,
        "[]",
        r#"{"docker_available":true}"#,
        Some("enc:k"),
    );

    // Seed an undecodable deployment_specs blob and a due pending_device_links row.
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted)
                 VALUES ('proxyrack', ?1, 'corrupt-unreadable-blob')",
                [wid],
            )?;
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, first_at, next_at, attempts, gave_up)
                 VALUES ('proxyrack', 'abcdef0123456789', 'box', '2026-06-15 11:00:00', '2026-06-15 11:30:00', 0, 0)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let outcome =
        cashpilot_server_jobs::jobs::retry_device_links::run_retry_device_links_at(&jobs, now)
            .await;
    assert_eq!(
        outcome,
        Outcome::Failed,
        "unreadable deployment_specs row must report an error"
    );
    let kept: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM pending_device_links WHERE slug = 'proxyrack' AND device_id = 'abcdef0123456789'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        kept, 1,
        "unreadable deployment spec must not delete the pending device link row"
    );

    // Control: once the deployment spec is readable and confirms another device ID,
    // the absent pending row IS deleted and the job succeeds.
    let valid_spec = store
        .fernet()
        .encrypt_value(&json!({"env": {"UUID": "1111111111111111"}}).to_string())
        .unwrap();
    store
        .with_connection(|c| {
            c.execute(
                "UPDATE deployment_specs SET spec_encrypted = ?1 WHERE slug = 'proxyrack' AND worker_id = ?2",
                params![valid_spec, wid],
            )
        })
        .unwrap();
    let outcome2 =
        cashpilot_server_jobs::jobs::retry_device_links::run_retry_device_links_at(&jobs, now)
            .await;
    assert_eq!(outcome2, Outcome::Success);
    let after: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM pending_device_links WHERE slug = 'proxyrack' AND device_id = 'abcdef0123456789'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        after, 0,
        "readable deployment spec confirming absence must delete the pending row"
    );
}

#[tokio::test]
async fn retry_device_links_gives_up_only_after_the_notice_is_stored() {
    use std::sync::atomic::AtomicBool;

    // Controllable local TLS server: /webhook (500 then 200) and /api/device/add (counts calls, returns 500).
    let webhook_ok = Arc::new(AtomicBool::new(false));
    let webhook_hits = Arc::new(AtomicUsize::new(0));
    let register_hits = Arc::new(AtomicUsize::new(0));

    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let ca_pem = cert.cert.pem();
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key_der = PrivateKeyDer::try_from(cert.key_pair.serialize_der()).unwrap();
    #[allow(deprecated)]
    let tls_cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls_cfg));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base_url = format!("https://localhost:{port}");

    let wh_ok_bg = webhook_ok.clone();
    let wh_hits_bg = webhook_hits.clone();
    let reg_hits_bg = register_hits.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let wh_ok = wh_ok_bg.clone();
            let wh_hits = wh_hits_bg.clone();
            let reg_hits = reg_hits_bg.clone();
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(tcp).await else {
                    return;
                };
                let svc = service_fn(move |req: Request<Incoming>| {
                    let wh_ok = wh_ok.clone();
                    let wh_hits = wh_hits.clone();
                    let reg_hits = reg_hits.clone();
                    async move {
                        let status = if req.uri().path() == "/webhook" {
                            wh_hits.fetch_add(1, Ordering::SeqCst);
                            if wh_ok.load(Ordering::SeqCst) {
                                StatusCode::OK
                            } else {
                                StatusCode::INTERNAL_SERVER_ERROR
                            }
                        } else {
                            reg_hits.fetch_add(1, Ordering::SeqCst);
                            StatusCode::INTERNAL_SERVER_ERROR
                        };
                        Ok::<_, hyper::Error>(
                            Response::builder()
                                .status(status)
                                .body(http_body_util::Full::new(bytes::Bytes::from_static(b"{}")))
                                .unwrap(),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let client = HttpClient::with_extra_pem_ca(Duration::from_secs(5), ca_pem.as_bytes()).unwrap();
    let overrides = EndpointOverrides::new().with_base("proxyrack", &base_url);
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let jobs = ServerJobs::new(store.clone(), settings, client, overrides)
        .with_notify(NotifyConfig::default().with_webhook(format!("{base_url}/webhook")));

    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let wid = insert_worker(
        &store,
        "cid-giveup",
        "giveup-box",
        "online",
        &hb,
        "[]",
        r#"{"docker_available":true}"#,
        Some("enc:k"),
    );
    let dev_id = "aabbccddeeff0011";
    let valid_spec = store
        .fernet()
        .encrypt_value(&json!({"env": {"UUID": dev_id}}).to_string())
        .unwrap();
    let first_at = (now - chrono::Duration::hours(25))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let next_at = (now - chrono::Duration::minutes(5))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('proxyrack', ?1, ?2)",
                params![wid, valid_spec],
            )?;
            c.execute(
                "INSERT INTO pending_device_links (slug, device_id, name, first_at, next_at, attempts, gave_up)
                 VALUES ('proxyrack', ?1, 'box', ?2, ?3, 3, 0)",
                params![dev_id, first_at, next_at],
            )?;
            c.execute(
                "INSERT OR REPLACE INTO config (key, value) VALUES ('proxyrack_api_key', 'test-dummy-key')",
                [],
            )?;
            // Part A: force alert insert failure.
            c.execute_batch(
                "CREATE TRIGGER block_alert_insert BEFORE INSERT ON alerts
                 BEGIN SELECT RAISE(ABORT, 'simulated alert write failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();

    // Run 1: alert insert fails -> must report error and NOT mark gave_up=1.
    let out1 =
        cashpilot_server_jobs::jobs::retry_device_links::run_retry_device_links_at(&jobs, now)
            .await;
    assert_eq!(
        out1,
        Outcome::Failed,
        "alert write failure on give-up must report Outcome::Failed"
    );
    let gave_up_after_fail: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT gave_up FROM pending_device_links WHERE slug = 'proxyrack' AND device_id = ?1",
                [dev_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        gave_up_after_fail, 0,
        "gave_up must remain 0 when recording the give-up notice fails"
    );
    let reg_after_run1 = register_hits.load(Ordering::SeqCst);

    // Drop the trigger so alert insert succeeds, while webhook still returns 500.
    store
        .with_connection(|c| c.execute_batch("DROP TRIGGER block_alert_insert;"))
        .unwrap();
    let out2 =
        cashpilot_server_jobs::jobs::retry_device_links::run_retry_device_links_at(&jobs, now)
            .await;
    assert_eq!(out2, Outcome::Success);
    jobs.fleet.drain_pushes(Duration::from_secs(5)).await;
    let reg_after_run2 = register_hits.load(Ordering::SeqCst);
    assert!(
        reg_after_run2 > reg_after_run1,
        "recovery sweep should attempt registration before giving up"
    );
    assert_eq!(
        webhook_hits.load(Ordering::SeqCst),
        1,
        "first give-up push should have been attempted"
    );
    let gave_up_after_ok: i64 = store
        .with_connection(|c| {
            c.query_row(
                "SELECT gave_up FROM pending_device_links WHERE slug = 'proxyrack' AND device_id = ?1",
                [dev_id],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(gave_up_after_ok, 1, "row should now be marked gave_up=1");
}

#[tokio::test]
async fn windowed_signals_post_stop_sweep_with_stale_inventory_does_not_restart_until_fresh_heartbeat()
 {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = fixed_now();
    let t0 = now.timestamp() as f64;
    let hb_t0 = now.format("%Y-%m-%d %H:%M:%S").to_string();

    let containers = json!([
        {"slug": "proxybase", "name": "cashpilot-proxybase", "status": "running", "deployed_by": "worker", "instance": 1}
    ])
    .to_string();
    let wid_direct = insert_worker(
        &store,
        "cid-stale-d",
        "stale-direct",
        "online",
        &hb_t0,
        &containers,
        r#"{"docker_available":true}"#,
        Some("enc:k"),
    );

    let routed_info = json!({
        "docker_available": true,
        "routes_read": true,
        "proxied": [
            {"slug": "proxybase", "proxy_id": 9, "status": "running", "held": false, "routed": true}
        ]
    })
    .to_string();
    let wid_routed = insert_worker(
        &store,
        "cid-stale-r",
        "stale-routed",
        "online",
        &hb_t0,
        "[]",
        &routed_info,
        Some("enc:k"),
    );

    let fake_logs = proxybase_restart_logs(&jobs);
    let caller = Arc::new(MockCaller {
        logs_resp: Mutex::new(json!({"filtered": true, "logs": fake_logs})),
        restarts: Mutex::new(Vec::new()),
    });
    let _ = jobs.worker_caller.set(caller.clone());

    // Owner stops both direct and routed copies at t0 + 5s while inventory is still at t0.
    jobs.fleet
        .record_owner_stop("proxybase", wid_direct, 1, t0 + 5.0);
    jobs.fleet
        .record_owner_stop("proxybase", wid_routed, 1, t0 + 5.0);

    // Next sweep starts AFTER Stop (t0 + 10s), still reading the stale t0 heartbeat.
    assert_eq!(
        run_windowed_signals_at(&jobs, t0 + 10.0).await,
        Outcome::Success
    );
    assert!(
        caller.restarts.lock().unwrap().is_empty(),
        "post-Stop sweep reading stale t0 inventory must not auto-restart direct or routed copies, got: {:?}",
        caller.restarts.lock().unwrap()
    );

    // Second sweep at t0 + 20s (still stale t0 heartbeat): stop marker must still protect both.
    assert_eq!(
        run_windowed_signals_at(&jobs, t0 + 20.0).await,
        Outcome::Success
    );
    assert!(
        caller.restarts.lock().unwrap().is_empty(),
        "second sweep still reading stale t0 inventory must not auto-restart after stop marker pruning"
    );

    // Once a fresh heartbeat arrives AFTER the stop (t0 + 30s) reporting running again,
    // a legitimate auto-restart is NOT blocked.
    let hb_fresh = (now + chrono::Duration::seconds(30))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    store
        .with_connection(|c| c.execute("UPDATE workers SET last_heartbeat = ?1", [&hb_fresh]))
        .unwrap();
    assert_eq!(
        run_windowed_signals_at(&jobs, t0 + 35.0).await,
        Outcome::Success
    );
    assert_eq!(
        caller.restarts.lock().unwrap().len(),
        2,
        "fresh heartbeat newer than stop must allow legitimate auto-restarts on both direct and routed copies"
    );
}

/// The owner or the traffic cap stopped it and keeps it stopped, so it is not a container that
/// went down.
#[tokio::test]
async fn a_held_routed_copy_raises_no_container_alert() {
    let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();
    for (held, alerts) in [(true, 0), (false, 1)] {
        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
        let info = json!({
            "docker_available": true, "containers_listed": true, "features": ["proxy_tunnel"],
            "proxied": [{"slug": "honeygain", "proxy_id": 3, "routed": true, "status": "exited",
                         "held": held, "finished_at": "2026-06-15T06:00:00+00:00"}]
        });
        let heartbeat = "2026-06-15 12:00:00";
        insert_worker(
            &store,
            "box",
            "box",
            "online",
            heartbeat,
            "[]",
            &info.to_string(),
            None,
        );
        assert_eq!(run_health_check_at(&jobs, now).await, Outcome::Success);
        let down = store.list_alerts_by_kind("container", 10).unwrap();
        assert_eq!(down.len(), alerts, "held: {held}");
    }
}

const OLD_PHONE: &str = "Google Pixel 7 (a1b2c3d4)";
const INSTALL_ID: &str = "770e8400e29b41d4a716446655440002";

fn insert_phone(store: &ServerStore, last_report: DateTime<Utc>) -> i64 {
    insert_worker(
        store,
        OLD_PHONE,
        OLD_PHONE,
        "online",
        &last_report.format("%Y-%m-%d %H:%M:%S").to_string(),
        "[]",
        r#"{"device_type":"android"}"#,
        Some("k"),
    )
}

fn insert_offline_alert(store: &ServerStore) -> i64 {
    store.with_connection(|c| {
        c.execute(
            "INSERT INTO alerts (kind, subject, message) VALUES ('worker', ?1, 'offline')",
            [OLD_PHONE],
        )
        .unwrap();
        c.last_insert_rowid()
    })
}

fn alert_subjects(store: &ServerStore) -> Vec<String> {
    store.with_connection(|c| {
        c.prepare("SELECT subject FROM alerts ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
}

#[tokio::test]
async fn a_phone_that_moves_keeps_its_count_of_online_sweeps() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = fixed_now();
    let id = insert_phone(&store, now);
    insert_offline_alert(&store);
    run_stale_workers_at(&jobs, now, Instant::now()).await;
    assert_eq!(alert_subjects(&store), [OLD_PHONE]);

    store
        .move_worker_client_id(id, OLD_PHONE, INSTALL_ID, "android")
        .unwrap();
    jobs.fleet.rename_worker_client_id(OLD_PHONE, INSTALL_ID);
    assert_eq!(alert_subjects(&store), [INSTALL_ID]);

    // The second sweep that finds it online clears the alert, as without a move.
    run_stale_workers_at(&jobs, now, Instant::now()).await;
    assert!(alert_subjects(&store).is_empty());
}

#[tokio::test]
async fn an_alert_of_a_phone_that_moved_during_the_sweep_lands_under_its_install_id() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = fixed_now();
    insert_phone(&store, now - ChronoDuration::hours(2));
    // The sweep has read the phone under its old id when it marks it offline.
    store
        .with_connection(|c| {
            c.execute_batch(&format!(
                "CREATE TRIGGER move_now AFTER UPDATE OF status ON workers BEGIN \
                 UPDATE workers SET client_id = '{INSTALL_ID}' WHERE id = NEW.id; END;"
            ))
        })
        .unwrap();
    run_stale_workers_at(&jobs, now, Instant::now()).await;
    assert_eq!(alert_subjects(&store), [INSTALL_ID]);
}

#[tokio::test]
async fn a_push_that_fails_after_the_move_frees_the_limit_of_the_install_id() {
    let dir = tempfile::tempdir().unwrap();
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let (store, jobs) = open_jobs(
        dir.path(),
        HttpClient::new(Duration::from_secs(5)),
        NotifyConfig::default().with_ntfy(format!("http://{closed}/topic")),
    );
    let limited = |id: &str| {
        let fleet = jobs.fleet.inner.lock().unwrap();
        fleet.worker_last_offline_push.contains_key(id)
    };
    let alert = insert_offline_alert(&store);
    {
        let mut fleet = jobs.fleet.inner.lock().unwrap();
        fleet
            .worker_last_offline_push
            .insert(OLD_PHONE.into(), Instant::now());
    }
    jobs.fleet.rename_worker_client_id(OLD_PHONE, INSTALL_ID);
    assert!(limited(INSTALL_ID) && !limited(OLD_PHONE));

    // Sent before the move, so it still names the old id.
    let now = fixed_now();
    cashpilot_server_jobs::notify::spawn_push_alert(
        &jobs, "worker", OLD_PHONE, "offline", "offline", alert, None, now,
    );
    jobs.fleet.drain_pushes(Duration::from_secs(10)).await;
    assert!(!limited(INSTALL_ID));
}

/// The deployment has no box of its own, so an online box that cannot read Docker may hold it.
#[tokio::test]
async fn an_online_box_without_docker_records_no_service_as_missing() {
    let sees = r#"{"docker_available":true,"containers_listed":true}"#;
    let blind = r#"{"docker_available":false,"containers_listed":true}"#;
    let ran = json!([{"slug": "honeygain", "name": "cashpilot-honeygain", "status": "running",
                      "deployed_by": "worker", "instance": 1}])
    .to_string();
    for (case, boxes, missing) in [
        (
            "the only box sees Docker",
            vec![("online", sees, "[]")],
            true,
        ),
        (
            "the only box is blind",
            vec![("online", blind, "[]")],
            false,
        ),
        (
            "a box that says nothing",
            vec![("online", "{}", "[]")],
            false,
        ),
        (
            "one of two is blind",
            vec![("online", sees, "[]"), ("online", blind, "[]")],
            false,
        ),
        (
            "the blind one is offline",
            vec![("online", sees, "[]"), ("offline", blind, "[]")],
            true,
        ),
        ("every box is offline", vec![("offline", sees, "[]")], false),
        ("there is no box at all", vec![], false),
        // What a blind box does report still counts.
        (
            "the blind one lists it",
            vec![("online", blind, ran.as_str())],
            false,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
        let now = fixed_now();
        let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
        for (n, (status, info, containers)) in boxes.iter().enumerate() {
            let name = format!("box-{n}");
            insert_worker(
                &store,
                &name,
                &name,
                status,
                &hb,
                containers,
                info,
                Some("k"),
            );
        }
        store
            .with_connection(|c| {
                c.execute(
                    "INSERT INTO deployments (slug, container_id, deployed_at, status)
                     VALUES ('honeygain', 'c1', '2026-06-14 12:00:00', 'running'),
                            ('grass', '', '2026-06-14 12:00:00', 'external')",
                    [],
                )
            })
            .unwrap();
        for after in [0, 40] {
            let at = now + ChronoDuration::minutes(after);
            run_health_check_at(&jobs, at).await;
        }
        let events = |detail: &str| -> i64 {
            store
                .with_connection(|c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM health_events WHERE slug = 'honeygain' AND event || ' ' || detail = ?1",
                        [detail],
                        |r| r.get(0),
                    )
                })
                .unwrap()
        };
        assert_eq!(
            events("check_down missing from heartbeat") > 0,
            missing,
            "{case}"
        );
        assert_eq!(
            !store.list_alerts_by_kind("missing", 10).unwrap().is_empty(),
            missing,
            "{case}"
        );
        let listed = boxes.iter().any(|b| b.2 != "[]");
        assert_eq!(events("check_ok ") > 0, listed, "{case}");
        // No box reports a service that is only tracked, and that is not a fault.
        let tracked: i64 = store
            .with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM health_events WHERE slug = 'grass'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(tracked, 0, "{case}");
        let alerts = store.list_alerts_by_kind("missing", 10).unwrap();
        assert!(alerts.iter().all(|a| a.subject != "grass"), "{alerts:?}");
    }
}

/// Android's background work runs every 15 minutes at most, so a phone is late after three.
#[tokio::test]
async fn a_phone_is_offline_after_three_missed_reports_and_a_box_after_three_minutes() {
    let phone = r#"{"os":"Android","device_type":"android"}"#;
    let old_phone = r#"{"os":"Android"}"#;
    let docker = r#"{"docker_available":true}"#;
    for (info, silent, offline_text) in [
        (phone, 16, None),
        (old_phone, 16, None),
        (phone, 46, Some("45 minutes")),
        (old_phone, 46, Some("45 minutes")),
        (docker, 2, None),
        (docker, 4, Some("3 minutes")),
        // A box whose report cannot be read is no phone.
        ("{}", 4, Some("3 minutes")),
        ("not json", 4, Some("3 minutes")),
    ] {
        let case = format!("{info} silent for {silent} minutes");
        let dir = tempfile::tempdir().unwrap();
        let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
        let now = fixed_now();
        let hb = (now - ChronoDuration::minutes(silent))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        insert_worker(&store, "cid", "pixel", "online", &hb, "[]", info, Some("k"));
        assert_eq!(
            run_stale_workers_at(&jobs, now, Instant::now()).await,
            Outcome::Success
        );
        let status = store.list_workers().unwrap()[0].status.clone();
        let wanted = if offline_text.is_some() {
            "offline"
        } else {
            "online"
        };
        assert_eq!(status, wanted, "{case}");
        let alerts = store.list_alerts_by_kind("worker", 10).unwrap();
        match offline_text {
            None => assert!(alerts.is_empty(), "{case}: {alerts:?}"),
            Some(text) => assert!(alerts[0].message.contains(text), "{case}: {alerts:?}"),
        }
    }
}
