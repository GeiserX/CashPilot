//! End-to-end HTTP parity tests for car S2 routes against 3.x oracle vectors:
//!   - `POST /api/collect` (`app/main.py:11664-11668`)
//!   - `GET /api/collector-alerts` (`app/main.py:14377-14473`)
//!   - `GET /api/notifications` & `PUT /api/notifications` (`app/routers/notifications.py:43-60`)
//!   - `GET /api/services/deployed` (`app/main.py:4698-5029`)

use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_scheduler::{
    Clock as SchedClock, Config as SchedConfig, Job, Outcome, Restored, Run,
};
use cashpilot_scheduler_runtime::{Failed, Jobs, Stamp, Stamps, Step, driver_with_steps};
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const ORACLE_JSON: &str = include_str!("fixtures/s2_collector_oracle.json");
const FROZEN_NOW_SQL: &str = "2026-12-20 12:00:00";

fn oracle() -> Value {
    serde_json::from_str(ORACLE_JSON).expect("valid s2_collector_oracle.json")
}

fn runtime_token(tag: &str) -> String {
    format!("cp-s2-{tag}-{}", std::process::id())
}

struct CountingJobs {
    collect_calls: Arc<AtomicUsize>,
}

impl Jobs for CountingJobs {
    async fn step(&self, _step: Step) -> Result<(), Failed> {
        Ok(())
    }

    async fn run(&self, run: Run) -> Outcome {
        if run.job == Job::Collect {
            self.collect_calls.fetch_add(1, Ordering::SeqCst);
            return Outcome::Collection {
                configured: 1,
                platforms_ok: 1,
            };
        }
        Outcome::Success
    }
}

struct EmptyStamps;

impl Stamps for EmptyStamps {
    async fn restore(&self) -> Restored {
        Restored::default()
    }

    async fn save(&self, _stamp: Stamp) -> Result<(), Failed> {
        Ok(())
    }
}

struct TestEnv {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
    reader_key: String,
    owner_cookie: String,
    viewer_cookie: String,
    writer_cookie: String,
    collect_calls: Arc<AtomicUsize>,
    scheduler: cashpilot_scheduler_runtime::Handle,
    owner_task: tokio::task::JoinHandle<cashpilot_scheduler_runtime::Report>,
}

impl TestEnv {
    async fn shutdown(self) {
        self.scheduler.shutdown();
        let _ = self.owner_task.await;
    }
}

fn seed_fixture(store: &ServerStore, bitping_fp: &str) {
    let enc = |plain: &str| store.fernet().encrypt_value(plain).unwrap();
    let long_err = format!("Honeygain login rejected: {}", "x".repeat(220));
    let drift_ignored =
        serde_json::to_string(&BTreeMap::from([("bitping|1", bitping_fp)])).unwrap();

    let worker1_containers = json!([
        {
            "slug": "honeygain",
            "name": "cashpilot-honeygain",
            "status": "running",
            "image": "honeygain/honeygain:latest",
            "cpu_percent": 1.25,
            "memory_mb": 64.5,
            "deployed_by": "worker",
            "instance": 1,
            "network": "cashpilot-isolated",
            "runtime": "runsc"
        },
        {
            "slug": "bitping",
            "name": "cashpilot-bitping",
            "status": "running",
            "image": "bitping/bitpingd:latest",
            "cpu_percent": 0.5,
            "memory_mb": 32.0,
            "deployed_by": "worker",
            "instance": 1,
            "network": "cashpilot-isolated",
            "runtime": "runc",
            "shape": {
                "image": "bitping/bitpingd:latest",
                "network_mode": "host",
                "restart_policy": "no"
            }
        },
        {
            "slug": "earnapp",
            "name": "cashpilot-earnapp",
            "status": "exited",
            "image": "fazalfarhan01/earnapp:lite",
            "cpu_percent": 0.0,
            "memory_mb": 0.0,
            "deployed_by": "worker",
            "instance": 1,
            "network": "bridge",
            "runtime": "runc",
            "held": "Stopped by LAN fence",
            "held_reason": {
                "code": "reason.fence.off",
                "params": {}
            },
            "shape": {
                "image": "fazalfarhan01/earnapp:lite",
                "network_mode": "host",
                "restart_policy": "no"
            }
        },
        {
            "slug": "traffmonetizer",
            "name": "user-tm",
            "status": "running",
            "image": "traffmonetizer/cli_v2:latest",
            "cpu_percent": 0.2,
            "memory_mb": 18.0,
            "deployed_by": "external",
            "instance": 1,
            "network": "bridge",
            "runtime": "runc",
            "shape": {
                "image": "traffmonetizer/cli_v2:latest",
                "network_mode": "host",
                "restart_policy": "no"
            }
        },
        {
            "slug": "proxyrack",
            "name": "cashpilot-proxyrack",
            "status": "restarting",
            "image": "proxyrack/pop:latest",
            "cpu_percent": 0.1,
            "memory_mb": 12.0,
            "deployed_by": "worker",
            "instance": 1,
            "fatal": "account_disabled",
            "fatal_at": "2026-12-20T11:58:00Z"
        },
        {
            "slug": "custom-mybox",
            "name": "cashpilot-custom-mybox",
            "status": "running",
            "image": "ghcr.io/example/mybox:v1",
            "cpu_percent": 0.3,
            "memory_mb": 20.0,
            "deployed_by": "worker",
            "instance": 1
        }
    ]);
    let worker1_sysinfo = json!({
        "docker_available": true,
        "containers_listed": true,
        "proxied_listed": true,
        "routes_read": true,
        "arch": "amd64",
        "os": "Linux",
        "isolation": {
            "mode": "on",
            "fence": { "state": "applied" }
        },
        "layers": {
            "runtimes": [
                { "name": "runsc", "gvisor": true, "hostnet": true },
                { "name": "runc", "gvisor": false, "hostnet": true }
            ]
        },
        "proxied": [
            {
                "slug": "packetstream",
                "name": "cashpilot-packetstream",
                "status": "running",
                "image": "packetstream/psclient:latest",
                "routed": true,
                "proxy_id": 7,
                "exit_ip": "203.0.113.10",
                "exit_country": "NL",
                "tunnel_status": "up",
                "held": null,
                "cpu_percent": null,
                "memory_mb": null
            }
        ]
    });
    let worker2_apps = json!([
        { "slug": "honeygain", "running": true, "net_tx_24h": 1000, "net_rx_24h": 2000 },
        { "slug": "repocket", "running": null, "net_tx_24h": 0, "net_rx_24h": 0 }
    ]);
    let worker2_sysinfo = json!({ "device_type": "android", "os": "Android" });

    let hg_val = enc(&runtime_token("hg-p"));
    let bp_val = enc(&runtime_token("bp-p"));
    let pr_val = enc(&runtime_token("pr-k"));
    let pawns_spec = enc(r#"{"image":"iproyal/pawns-cli:latest"}"#);
    let custom_def = enc(r#"{"name":"My Box","image":"ghcr.io/example/mybox:v2"}"#);

    store
        .with_connection(|conn| -> rusqlite::Result<()> {
            conn.execute(
                "INSERT INTO users (id, username, password, role) VALUES (1, 'owner1', 'unused', 'owner')",
                [],
            )?;
            conn.execute(
                "INSERT INTO users (id, username, password, role) VALUES (2, 'viewer1', 'unused', 'viewer')",
                [],
            )?;
            conn.execute(
                "INSERT INTO users (id, username, password, role) VALUES (3, 'writer1', 'unused', 'writer')",
                [],
            )?;

            for (k, v) in [
                ("honeygain_email", "hg@example.com".to_owned()),
                ("honeygain_password", hg_val),
                ("bitping_email", "bp@example.com".to_owned()),
                ("bitping_password", bp_val),
                ("proxyrack_api_key", pr_val),
                (
                    "_balance_read_at:proxyrack",
                    "2026-12-20 10:00:00".to_owned(),
                ),
                ("drift_ignored", drift_ignored),
            ] {
                conn.execute(
                    "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?1, ?2, ?3)",
                    rusqlite::params![k, v, FROZEN_NOW_SQL],
                )?;
            }

            conn.execute(
                "INSERT INTO workers \
                 (id, client_id, name, url, status, containers, apps, system_info, last_heartbeat) \
                 VALUES (1, 'worker-alpha-cid', 'node-alpha', 'http://10.0.0.1:8081', 'online', \
                 ?1, '[]', ?2, '2026-12-20 11:59:30')",
                rusqlite::params![
                    worker1_containers.to_string(),
                    worker1_sysinfo.to_string()
                ],
            )?;
            conn.execute(
                "INSERT INTO workers \
                 (id, client_id, name, url, status, containers, apps, system_info, last_heartbeat) \
                 VALUES (2, 'phone-1-cid', 'phone-1', '', 'online', '[]', ?1, ?2, '2026-12-20 11:59:30')",
                rusqlite::params![worker2_apps.to_string(), worker2_sysinfo.to_string()],
            )?;

            conn.execute(
                "INSERT INTO deployments (slug, container_id, status, deployed_at) \
                 VALUES ('grass', '', 'external', '2026-12-19 00:00:00')",
                [],
            )?;
            conn.execute(
                "INSERT INTO deployments (slug, container_id, status, deployed_at) \
                 VALUES ('pawns', 'cid-pawns', 'running', '2026-12-20 10:00:00')",
                [],
            )?;
            conn.execute(
                "INSERT INTO deployments (slug, container_id, status, deployed_at) \
                 VALUES ('honeygain', 'cid-hg', 'running', '2026-12-20 10:00:00')",
                [],
            )?;
            conn.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) \
                 VALUES ('pawns', 1, ?1, '2026-12-20 10:00:00')",
                [&pawns_spec],
            )?;
            conn.execute(
                "INSERT INTO custom_services (slug, definition_encrypted, created_at) \
                 VALUES ('custom-mybox', ?1, '2026-12-19 00:00:00')",
                [&custom_def],
            )?;

            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source) \
                 VALUES ('honeygain', 12.5, 'USD', '2026-12-20', 'server')",
                [],
            )?;
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source) \
                 VALUES ('grass', 450.0, 'POINTS', '2026-12-20', 'server')",
                [],
            )?;

            for (slug, ev, ts) in [
                ("honeygain", "check_ok", "2026-12-20 11:00:00"),
                ("honeygain", "check_ok", "2026-12-20 10:00:00"),
                ("honeygain", "check_ok", "2026-12-20 09:00:00"),
                ("honeygain", "check_down", "2026-12-20 08:00:00"),
                ("honeygain", "restart", "2026-12-19 12:00:00"),
                ("honeygain", "crash", "2026-12-19 11:00:00"),
                ("honeygain", "crash", "2026-12-19 10:00:00"),
                ("honeygain", "crash", "2026-12-19 09:00:00"),
            ] {
                conn.execute(
                    "INSERT INTO health_events (slug, event, detail, created_at) \
                     VALUES (?1, ?2, '', ?3)",
                    rusqlite::params![slug, ev, ts],
                )?;
            }

            conn.execute(
                "INSERT INTO alerts (kind, subject, message, category, push_pending, created_at) \
                 VALUES ('collector', 'honeygain', ?1, 'auth', 0, '2026-12-20 11:50:00')",
                [&long_err],
            )?;
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, category, push_pending, created_at) \
                 VALUES ('notice', 'bitping', 'Link device in dashboard', NULL, 0, '2026-12-20 11:45:00')",
                [],
            )?;
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, category, push_pending, created_at) \
                 VALUES ('worker', 'worker-alpha-cid', 'Worker offline briefly', NULL, 0, '2026-12-20 11:40:00')",
                [],
            )?;
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, category, push_pending, created_at) \
                 VALUES ('activity_mail', 'worker-alpha-cid:honeygain', 'Container opened SMTP port 25', NULL, 0, '2026-12-20 11:30:00')",
                [],
            )?;
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, category, push_pending, created_at) \
                 VALUES ('activity_lan', 'worker-alpha-cid:earnapp', 'Old LAN probe >24h ago', NULL, 0, '2026-12-18 11:30:00')",
                [],
            )?;
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, category, push_pending, created_at) \
                 VALUES ('collector', 'proxyrack', 'Auth refused', 'auth', 0, '2026-12-20 11:55:00')",
                [],
            )?;
            conn.execute(
                "INSERT INTO alerts (kind, subject, message, category, push_pending, refused_at, account_evidence, created_at) \
                 VALUES ('account_disabled', 'proxyrack', 'Proxyrack disabled this account', 'collector', 0, \
                 '2026-12-20 11:58:00', '{\"collector_at\":\"2026-12-20T11:58:00Z\"}', '2026-12-20 11:58:00')",
                [],
            )?;
            conn.execute(
                "INSERT OR REPLACE INTO collection_status (id, succeeded) VALUES (1, 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
}

async fn setup_env() -> TestEnv {
    setup_at(false, 42).await
}

async fn setup_at(january: bool, age: usize) -> TestEnv {
    let vec = oracle();
    let bitping_fp = vec["bitping_fingerprint"].as_str().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    seed_fixture(&store, bitping_fp);
    let store = Arc::new(store);

    let collect_calls = Arc::new(AtomicUsize::new(0));
    let sched_cfg = SchedConfig {
        collection_interval_minutes: std::num::NonZeroU32::new(30).unwrap(),
        collection_timeout: None,
        updates_enabled: false,
        enabled_jobs: Some(&[Job::Collect]),
    };
    let elapsed = Arc::new(AtomicUsize::new(0));
    let clock = elapsed.clone();
    let (scheduler, owner) = driver_with_steps(
        sched_cfg,
        &[],
        CountingJobs {
            collect_calls: collect_calls.clone(),
        },
        EmptyStamps,
        move || SchedClock {
            wall: Duration::from_secs(1_797_768_000),
            monotonic: Duration::from_secs(clock.load(Ordering::SeqCst) as u64),
        },
    );
    let owner_task = tokio::spawn(owner);
    let _ = scheduler.snapshot().await.expect("scheduler ready");

    elapsed.store(age, Ordering::SeqCst);
    let secret = Secret::new(runtime_token("session"));
    let admin_key = runtime_token("admin");
    let reader_key = runtime_token("reader");
    let fleet_key = runtime_token("fleet");

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: secret,
        bearer: BearerKeys {
            admin: Some(Secret::new(admin_key)),
            readonly: Some(Secret::new(reader_key.clone())),
            fleet: Some(Secret::new(fleet_key)),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 30,
        trusted_proxy: false,
        scheduler: Some(scheduler.clone()),
        rates: None,
        fixed_now: Some(
            if january {
                Utc.with_ymd_and_hms(2027, 1, 15, 12, 0, 0)
            } else {
                Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0)
            }
            .unwrap(),
        ),
    })
    .unwrap();

    let owner_cookie = format!(
        "cashpilot_session={}",
        routers.auth.sessions.create_token(1, "owner1", Role::Owner)
    );
    let viewer_cookie = format!(
        "cashpilot_session={}",
        routers
            .auth
            .sessions
            .create_token(2, "viewer1", Role::Viewer)
    );
    let writer_cookie = format!(
        "cashpilot_session={}",
        routers
            .auth
            .sessions
            .create_token(3, "writer1", Role::Writer)
    );

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        reader_key,
        owner_cookie,
        viewer_cookie,
        writer_cookie,
        collect_calls,
        scheduler,
        owner_task,
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "testserver");
    if let Some(key) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    for &(k, v) in extra_headers {
        builder = builder.header(k, v);
    }
    let req_body = match body {
        Some(s) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(s.to_owned())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn post_collect_matches_3x_oracle_and_dispatches_collector() {
    let env = setup_env().await;
    let expected = &oracle()["post_collect"];

    let (st, _) = send(
        &env.app,
        Method::POST,
        "/api/collect",
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["anon"]["status"].as_u64().unwrap() as u16
    );

    let (st, body) = send(
        &env.app,
        Method::POST,
        "/api/collect",
        Some(&env.reader_key),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["reader"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(body, expected["reader"]["body"]);

    let (st, body) = send(
        &env.app,
        Method::POST,
        "/api/collect",
        None,
        Some(&env.viewer_cookie),
        &[("Origin", "http://testserver")],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["viewer"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(body, expected["viewer"]["body"]);

    let (st, body) = send(
        &env.app,
        Method::POST,
        "/api/collect",
        None,
        Some(&env.writer_cookie),
        &[("Origin", "http://testserver")],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["writer"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(body, expected["writer"]["body"]);

    // Wait briefly for the spawned scheduler collect task to increment counter.
    for _ in 0..40 {
        if env.collect_calls.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        env.collect_calls.load(Ordering::SeqCst) >= 1,
        "POST /api/collect must dispatch Job::Collect"
    );

    env.shutdown().await;
}

#[tokio::test]
async fn get_collector_alerts_matches_3x_oracle() {
    let env = setup_env().await;
    let expected = &oracle()["get_collector_alerts"];

    let (st, _) = send(
        &env.app,
        Method::GET,
        "/api/collector-alerts",
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["anon_status"].as_u64().unwrap() as u16
    );

    let (st, _) = send(
        &env.app,
        Method::GET,
        "/api/collector-alerts",
        Some(&env.reader_key),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["reader_status"].as_u64().unwrap() as u16
    );

    let (st, viewer_body) = send(
        &env.app,
        Method::GET,
        "/api/collector-alerts",
        None,
        Some(&env.viewer_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["viewer"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(viewer_body, expected["viewer"]["body"]);

    let (st, owner_body) = send(
        &env.app,
        Method::GET,
        "/api/collector-alerts",
        None,
        Some(&env.owner_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["owner"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(owner_body, expected["owner"]["body"]);

    env.shutdown().await;
}

#[tokio::test]
async fn notifications_get_and_put_match_3x_oracle() {
    let env = setup_env().await;
    let expected = &oracle()["notifications"];

    let (st, body) = send(
        &env.app,
        Method::GET,
        "/api/notifications",
        None,
        Some(&env.viewer_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["viewer_status"].as_u64().unwrap() as u16
    );
    assert_eq!(body, expected["viewer_body"]);

    let (st, body) = send(
        &env.app,
        Method::GET,
        "/api/notifications",
        None,
        Some(&env.owner_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["get_default_en"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(body, expected["get_default_en"]["body"]);

    let (st, body) = send(
        &env.app,
        Method::GET,
        "/api/notifications",
        None,
        Some(&env.owner_cookie),
        &[("Accept-Language", "es")],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["get_default_es"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(body, expected["get_default_es"]["body"]);

    let (st, body) = send(
        &env.app,
        Method::PUT,
        "/api/notifications",
        None,
        Some(&env.owner_cookie),
        &[("Origin", "http://testserver")],
        Some(r#"{"quiet":{"from":"25:00"}}"#),
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["put_bad_time"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(body, expected["put_bad_time"]["body"]);

    let payload = serde_json::to_string(&expected["put_payload"]).unwrap();
    let (st, body) = send(
        &env.app,
        Method::PUT,
        "/api/notifications",
        None,
        Some(&env.owner_cookie),
        &[("Origin", "http://testserver")],
        Some(&payload),
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["put_ok"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(body, expected["put_ok"]["body"]);

    // Verify audit event recorded with real owner username.
    let audit_count: i64 = env
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM audit_events WHERE action = 'notifications_saved' AND actor = 'owner1' AND actor_uid = 1",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(audit_count, 1);

    // Verify GET /api/collector-alerts badge_off updated after PUT /api/notifications.
    let (st, alerts_body) = send(
        &env.app,
        Method::GET,
        "/api/collector-alerts",
        None,
        Some(&env.owner_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        alerts_body["badge_off"],
        expected["alerts_badge_off_after_put"]
    );

    env.shutdown().await;
}

#[tokio::test]
async fn get_services_deployed_matches_3x_oracle_for_owner_and_reader() {
    let env = setup_env().await;
    let expected = &oracle()["get_services_deployed"];

    let (st, _) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        None,
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["anon_status"].as_u64().unwrap() as u16
    );

    let (st, owner_body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        None,
        Some(&env.owner_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["owner"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(owner_body, expected["owner"]["body"]);

    let (st, reader_body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        Some(&env.reader_key),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(
        st.as_u16(),
        expected["reader"]["status"].as_u64().unwrap() as u16
    );
    assert_eq!(reader_body, expected["reader"]["body"]);

    env.shutdown().await;
}

#[tokio::test]
async fn notifications_edge_cases_method_405_and_owner_timezone() {
    let env = setup_env().await;

    // Unsupported method -> 405
    let (st, _) = send(
        &env.app,
        Method::POST,
        "/api/notifications",
        None,
        Some(&env.owner_cookie),
        &[("Origin", "http://testserver")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);

    // Owner timezone America/New_York at 2026-12-20T12:00:00Z = 07:00 EST -> inside 21:00..09:00 quiet hours
    env.store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO user_preferences (user_id, timezone) VALUES (1, 'America/New_York')",
                [],
            )
        })
        .unwrap();
    let (st, body) = send(
        &env.app,
        Method::GET,
        "/api/notifications",
        None,
        Some(&env.owner_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["timezone"], "America/New_York");
    assert_eq!(body["quiet_now"], true);

    env.shutdown().await;
}

async fn check_bell(case: &str, sql: &str) {
    let env = setup_at(
        case.starts_with("tax_"),
        if case == "stale" { 4501 } else { 42 },
    )
    .await;
    let vectors = oracle();
    let encrypt = |text: &str| env.store.fernet().encrypt_value(text).unwrap();
    env.store.with_connection(|conn| {
        conn.execute_batch(sql)?;
        match case {
            "proxy_cap" => {
                conn.execute("INSERT INTO proxies(id,definition_encrypted,state) VALUES(1,?1,?2)", [
                    encrypt(r#"{"name":"Home exit","url":"socks5://203.0.113.5:1080"}"#),
                    json!({"capped_at":"2026-12-20 11:00:00"}).to_string()])?;
            }
            "claim_paused" => {
                conn.execute("INSERT INTO config(key,value) VALUES('mysterium_password',?1)",[encrypt("my-pass")])?;
                conn.execute("INSERT INTO claim_state(slug,auto_enabled,enabled_by,enabled_at,paused,login_fp) VALUES('mysterium',1,1,'2026-12-19 00:00:00','captcha',?1)",[vectors["claim_fingerprint"].as_str().unwrap()])?;
            }
            _ => {}
        }
        Ok::<_,rusqlite::Error>(())
    }).unwrap();
    for role in ["owner", "viewer", "changed_login"] {
        let expected = &vectors["cases"][case][role];
        if role != "owner" && expected.is_null() {
            continue;
        }
        if role == "changed_login" {
            env.store
                .with_connection(|conn| {
                    conn.execute(
                        "UPDATE config SET value='other@example.com' WHERE key='mysterium_email'",
                        [],
                    )
                })
                .unwrap();
        }
        let cookie = if role == "viewer" {
            &env.viewer_cookie
        } else {
            &env.owner_cookie
        };
        let (status, mut body) = send(
            &env.app,
            Method::GET,
            "/api/collector-alerts",
            None,
            Some(cookie),
            &[],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        if case == "tax_payout" {
            // No reading is left, so the refused login was never read. 3.x has no such field.
            let honeygain = body["alerts"][2].as_object_mut().unwrap();
            assert_eq!(honeygain["platform"], "honeygain");
            assert_eq!(honeygain.remove("never_read"), Some(json!(true)));
        }
        assert_eq!(&body, expected, "{case}/{role}");
    }
    env.shutdown().await;
}

#[tokio::test]
async fn claim_paused() {
    check_bell("claim_paused", "INSERT INTO config(key,value) VALUES('mysterium_email','my@example.com');
        INSERT INTO deployments(slug,container_id,status,deployed_at) VALUES('mysterium','','external','2026-12-19 00:00:00');
        INSERT INTO earnings(platform,balance,currency,date,source) VALUES('mysterium',1.5,'MYST','2026-12-20','server');").await;
}

#[tokio::test]
async fn tax_zero() {
    check_bell("tax_zero", "DELETE FROM earnings;
        INSERT INTO earnings(platform,balance,currency,date,source) VALUES('honeygain',0,'USD','2026-06-01','server');").await;
}

#[tokio::test]
async fn tax_payout() {
    check_bell("tax_payout", "DELETE FROM earnings;
        INSERT INTO payouts(platform,amount,currency,confirmed,detected_at) VALUES('honeygain',20,'USD',1,'2026-07-01 10:00:00');").await;
}

#[tokio::test]
async fn tax_done() {
    check_bell(
        "tax_done",
        "INSERT INTO config(key,value) VALUES('tax_export_reminder_done','2027-01-02 12:00:00');",
    )
    .await;
}

#[tokio::test]
async fn retention() {
    check_bell("retention", "INSERT INTO alerts(kind,subject,message,push_pending,created_at)
        VALUES('retention','earnings','Retention stopped: a purge would change a report',0,'2026-12-20 11:20:00');").await;
}

#[tokio::test]
async fn proxy_cap() {
    check_bell("proxy_cap", "").await;
}

#[tokio::test]
async fn stale() {
    check_bell("stale", "").await;
}

#[tokio::test]
async fn broken_claim_column_surfaces_error() {
    // Like 3.x, log this failure while keeping the rest of the bell available.
    if std::env::var_os("S2_COLUMN_CHILD").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "broken_claim_column_surfaces_error",
                "--nocapture",
            ])
            .env("S2_COLUMN_CHILD", "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert!(log.contains("Bell: could not check auto-claim"), "{log}");
        return;
    }
    let env = setup_env().await;
    env.store
        .with_connection(|conn| {
            conn.execute_batch("ALTER TABLE claim_state RENAME COLUMN auto_enabled TO broken")
        })
        .unwrap();
    let (status, _) = send(
        &env.app,
        Method::GET,
        "/api/collector-alerts",
        None,
        Some(&env.owner_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    env.shutdown().await;
}

#[tokio::test]
async fn tz_utc_env() {
    // Set TZ on an isolated child so parallel tests never see a process-wide change.
    if std::env::var_os("S2_TZ_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tz_utc_env", "--nocapture"])
            .env("S2_TZ_CHILD", "1")
            .env("TZ", "America/New_York")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    check_zone("tz_utc_env", "UTC").await;
    // ZoneInfo on Linux requires the exact IANA name. A case-insensitive
    // filesystem must not make the misspelled owner zone beat the TZ fallback.
    check_zone("tz_utc_env", "europe/madrid").await;
}

#[tokio::test]
async fn tz_space() {
    check_zone("tz_space", " Europe/Madrid").await;
}

async fn check_zone(case: &str, zone: &str) {
    let env = setup_env().await;
    env.store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO user_preferences(user_id,timezone) VALUES(1,?1)",
                [zone],
            )
        })
        .unwrap();
    let (status, body) = send(
        &env.app,
        Method::GET,
        "/api/notifications",
        None,
        Some(&env.owner_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json!({"timezone":body["timezone"],"quiet_now":body["quiet_now"]}),
        oracle()["cases"][case]
    );
    env.shutdown().await;
}

#[tokio::test]
async fn balances() {
    check_balance("balances","INSERT INTO earnings(platform,balance,currency,date,source) VALUES('grass',100,'POINTS','2026-12-01','server');").await;
}

#[tokio::test]
async fn accounts() {
    check_balance("accounts","INSERT INTO earnings(platform,balance,currency,date,source,account_id) VALUES
        ('grass',35,'POINTS','2026-12-20','server','one'),('grass',65,'POINTS','2026-12-20','server','two'),
        ('grass',300,'POINTS','2026-12-20','server','old');
        UPDATE source_accounts SET retired=1 WHERE account_id='old';").await;
}

async fn check_balance(case: &str, sql: &str) {
    let env = setup_env().await;
    env.store
        .with_connection(|conn| conn.execute_batch(sql))
        .unwrap();
    let (status, body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        None,
        Some(&env.owner_cookie),
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let grass = body
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["slug"] == "grass")
        .unwrap();
    assert_eq!(grass, &oracle()["cases"][case]);
    env.shutdown().await;
}

#[tokio::test]
async fn put_variants() {
    let env = setup_env().await;
    for case in oracle()["put_variants"].as_array().unwrap() {
        let raw = case["raw"].as_str().unwrap();
        let (status, body) = send(
            &env.app,
            Method::PUT,
            "/api/notifications",
            None,
            Some(&env.owner_cookie),
            &[("Origin", "http://testserver")],
            Some(raw),
        )
        .await;
        assert_eq!(
            json!([status.as_u16(), body]),
            json!([case["status"], case["body"]]),
            "{raw:?}"
        );
    }
    env.shutdown().await;
}

#[test]
fn deployed_hints_scope_is_documented() {
    let plan = include_str!("../../../PLAN.md");
    let route = plan
        .lines()
        .find(|line| line.starts_with("| `GET /api/services/deployed`"))
        .unwrap();
    assert!(!route.contains("full 3.x parity"));
    assert!(
        plan.lines()
            .any(|line| line.contains("_windowed_hints") && line.contains("CARRIED"))
    );
}
