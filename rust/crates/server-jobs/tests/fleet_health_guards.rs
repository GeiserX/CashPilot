//! Targeted guard tests for fleet and health jobs:
//! - All 10 review guard cases (unmanaged/held/unfiltered restarts, conditional offline mark,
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

/// Guards 1, 2, 3 (wrong restarts) + M1 + M8:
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

    // M1: missing worker_caller returns Outcome::Failed.
    assert_eq!(run_windowed_signals_at(&jobs, t0).await, Outcome::Failed);

    let fake_logs = proxybase_restart_logs(&jobs);
    let mock = Arc::new(MockCaller {
        logs_resp: Mutex::new(json!({"filtered": true, "logs": fake_logs})),
        restarts: Mutex::new(Vec::new()),
    });
    let _ = jobs.worker_caller.set(mock.clone());

    // Guard 1 & 2: unmanaged direct containers ("cashpilot", "external", "") + held proxied copy.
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

    // Guard 3: managed copy (`deployed_by = "direct"`) with unfiltered logs (`filtered: false`) -> NO restart, NO hints.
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

/// Guard 4 (wrong offline mark) + B3 (worker enrols during hanging push) + Guard 8 (6h push floor) + Guard 9 (quiet hours).
#[tokio::test]
async fn stale_workers_guards_conditional_offline_concurrent_enroll_push_floor_and_quiet_hours() {
    let dir = tempfile::tempdir().unwrap();
    let tls = spawn_tls_webhook(false).await;
    let client =
        HttpClient::with_extra_pem_ca(Duration::from_secs(5), tls.ca_pem.as_bytes()).unwrap();
    let notify = NotifyConfig::default().with_webhook(format!("{}/hook", tls.base_url));
    let (store, jobs) = open_jobs(dir.path(), client, notify);
    let now = fixed_now();

    // Guard 4: `mark_worker_offline_if_unchanged` refuses when a newer heartbeat arrived.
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

    // B3: worker enrols (gets api_key_enc) while sweep holds stale snapshot -> conditional delete preserves it!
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
    // Guard 8: 6-hour offline push limit prevents a second push inside 6h even after alert row is cleared.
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

    // Guard 9: quiet hours with let_through="none" suppress offline worker pushes (22:30 UTC inside 21:00-09:00).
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

/// Guards 5, 6, 7, 10 + M5 (scoped missing clear) + M2 (setters) + Minor 2 (RFC 2047 ntfy title).
#[tokio::test]
async fn health_check_guards_grace_incomplete_disabled_unjudged_scoped_missing_and_ntfy_title() {
    let dir = tempfile::tempdir().unwrap();
    let (store, jobs) = open_jobs(dir.path(), HttpClient::default(), NotifyConfig::default());
    let now = fixed_now();
    let hb = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let deployed_old = (now - ChronoDuration::hours(2))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();

    // Guard 5 (down grace = 30 min): container exited 15 min ago must NOT alert!
    let down_15m = (now - ChronoDuration::minutes(15)).to_rfc3339();
    // Guard 7: container with account_disabled fatal must suppress container alert even after 35 min!
    let down_35m = (now - ChronoDuration::minutes(35)).to_rfc3339();
    let containers = json!([
        {"slug": "honeygain", "name": "cashpilot-honeygain", "status": "exited", "deployed_by": "worker", "instance": 1, "finished_at": down_15m, "exit_code": 1},
        {"slug": "pawns", "name": "cashpilot-pawns", "status": "exited", "deployed_by": "worker", "instance": 1, "finished_at": down_35m, "fatal": "account_disabled", "fatal_at": down_35m},
        {"slug": "pawns", "name": "cashpilot-pawns-2", "status": "exited", "deployed_by": "worker", "instance": 2, "finished_at": down_35m, "exit_code": 1}
    ])
    .to_string();
    // Guard 6: worker reports `containers_listed: false` -> incomplete inventory!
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

    // Guard 10: proxied alert is NOT cleared while worker cannot be judged (`proxied_listed: false`).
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

    // M5: scoped missing-alert clearing: box-a recovers while box-b is newly missing -> box-a alert clears!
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

    // M2: FleetHealthState setters work cleanly.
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

    // Minor 2: non-ASCII ntfy titles are RFC 2047 UTF-8 Base64 encoded.
    assert_eq!(encode_ntfy_title("Worker offline"), "Worker offline");
    let encoded = encode_ntfy_title("Alerta: «ó»");
    assert!(encoded.is_ascii());
    assert!(encoded.starts_with("=?utf-8?B?") && encoded.ends_with("?="));
}
