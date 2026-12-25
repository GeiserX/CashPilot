mod common;

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::Path,
    http::{Method, Request, StatusCode, header},
    routing::{delete, post},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::{
    proxy_caps,
    router::{ServerRouterConfig, build_routers},
};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::NaiveDate;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tower::ServiceExt;

const TYPED_BY_OWNER: &str = "FixturePass123!";
const READONLY_KEY: &str = "fixture-ro-key";
const ADMIN_KEY: &str = "fixture-adm-key";
const FLEET_KEY: &str = "fixture-flt-key";
const METRICS_KEY: &str = "fixture-met-key";

struct TestEnv {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
    owner_cookie: String,
}

fn setup_server() -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password(TYPED_BY_OWNER).unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
    });

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("fixture-secret-key"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: Some(Secret::new(FLEET_KEY)),
            metrics: Some(Secret::new(METRICS_KEY)),
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: true,
        fleet_tls_enabled: true,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    let owner_tok = routers.auth.sessions.create_token(1, "owner", Role::Owner);

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        owner_cookie: format!("cashpilot_session={owner_tok}"),
    }
}

async fn req_json(
    app: &Router,
    cookie: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, "http://localhost")
        .header(header::HOST, "localhost");
    let body = if let Some(v) = body {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
        Body::from(v.to_string())
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

async fn send_heartbeat(
    app: &Router,
    client_id: &str,
    name: &str,
    worker_url: &str,
    worker_key: &str,
    proxied: Value,
) -> (StatusCode, Value) {
    let payload = json!({
        "client_id": client_id,
        "name": name,
        "url": worker_url,
        "containers": [],
        "system_info": {
            "features": ["proxy_tunnel"],
            "containers_listed": true,
            "proxied": proxied,
        },
    });
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {worker_key}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

async fn spawn_mock(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind((common::local_ip(), 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

fn seed_worker(store: &ServerStore, wid: i64, client_id: &str, name: &str, url: &str, key: &str) {
    let key_enc = store.fernet().encrypt_value(key).unwrap();
    store.with_connection(|c| {
        c.execute(
            "INSERT INTO workers (id, name, client_id, url, status, key_confirmed, api_key_enc, system_info, containers)
             VALUES (?1, ?2, ?3, ?4, 'online', 1, ?5, '{\"features\":[\"proxy_tunnel\"]}', '[]')",
            rusqlite::params![wid, name, client_id, url, key_enc],
        )
        .unwrap();
    });
}

fn seed_proxy(store: &ServerStore, pid: i64, def: Value, state: Value) {
    let def_enc = store.fernet().encrypt_value(&def.to_string()).unwrap();
    store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxies (id, definition_encrypted, state) VALUES (?1, ?2, ?3)",
            rusqlite::params![pid, def_enc, state.to_string()],
        )
        .unwrap();
    });
}

fn seed_copy(
    store: &ServerStore,
    pid: i64,
    wid: i64,
    slug: &str,
    stopped_by_cap: bool,
    removing_since: Option<&str>,
) {
    store.with_connection(|c| {
        c.execute(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, removing_since)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![pid, wid, slug, i64::from(stopped_by_cap), removing_since],
        )
        .unwrap();
    });
}

fn read_proxy_state(store: &ServerStore, pid: i64) -> Value {
    let raw: String = store.with_connection(|c| {
        c.query_row("SELECT state FROM proxies WHERE id = ?1", [pid], |r| {
            r.get(0)
        })
        .unwrap()
    });
    serde_json::from_str(&raw).unwrap()
}

fn read_copy_stopped_by_cap(store: &ServerStore, pid: i64, wid: i64, slug: &str) -> bool {
    store.with_connection(|c| {
        c.query_row(
            "SELECT stopped_by_cap FROM proxied_copies WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
            rusqlite::params![pid, wid, slug],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    })
}

/// Takes the mark away that the server saves before a stop, so that a later wait for the mark
/// shows that the server handled the answer.
fn forget_early_mark(store: &ServerStore, pid: i64, wid: i64, slug: &str) {
    store.with_connection(|c| {
        c.execute(
            "UPDATE proxied_copies SET stopped_by_cap = 0 WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = ?3",
            rusqlite::params![pid, wid, slug],
        )
        .unwrap();
    });
}

/// The cap alert is saved after every stop of its round was answered.
async fn wait_for_cap_round(store: &ServerStore, pid: i64) {
    wait_until(|| {
        store.with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'proxy_cap' AND subject = ?1",
                [pid.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        }) > 0
    })
    .await;
}

async fn wait_until(mut cond: impl FnMut() -> bool) {
    for _ in 0..400 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(cond(), "condition did not become true within 10s");
}

fn capped_def(name: &str, cap_gb: f64, pct: i64, reset_day: Option<i64>) -> Value {
    json!({
        "name": name,
        "kind": "socks5",
        "host": "198.51.100.10",
        "port": 1080,
        "username": "",
        "password": "",
        "auth_key": "",
        "wg_config": "",
        "exit_node": "",
        "login_server": "",
        "rotating": false,
        "cap_gb": cap_gb,
        "cap_threshold_pct": pct,
        "reset_day": reset_day,
    })
}

#[allow(clippy::too_many_arguments)]
fn entry(
    pid: i64,
    slug: &str,
    tid: &str,
    rx: i64,
    tx: i64,
    started: &str,
    status: &str,
    tunnel_status: &str,
) -> Value {
    json!({
        "proxy_id": pid,
        "slug": slug,
        "tunnel_container_id": tid,
        "tunnel_started_at": started,
        "net_rx_bytes": rx,
        "net_tx_bytes": tx,
        "status": status,
        "tunnel_status": tunnel_status,
        "exit_ip": "81.61.1.9",
        "exit_country": "ES",
    })
}

// ---------------------------------------------------------------------------
// 1. Pure accounting unit tests + 3.x oracle differential series
// ---------------------------------------------------------------------------

#[test]
fn differential_series_matches_3x_proxies_account_step_by_step() {
    let defn = json!({
        "name": "Home Proxy",
        "cap_gb": 1,
        "cap_threshold_pct": 90,
        "reset_day": 15,
    });
    let mk = |rx: i64, tx: i64, tid: &str, started: &str, ip: &str, country: &str| {
        json!({
            "tunnel_container_id": tid,
            "net_rx_bytes": rx,
            "net_tx_bytes": tx,
            "tunnel_started_at": started,
            "exit_ip": ip,
            "exit_country": country,
        })
    };

    let mut s = json!({});

    // Step 1: first reading
    let (s1, c1) = proxy_caps::account(
        &s,
        &defn,
        7,
        &[mk(
            100_000_000,
            50_000_000,
            "t1",
            "2026-11-01T00:00:00Z",
            "81.61.1.9",
            "ES",
        )],
        1_793_750_400.0,
    );
    assert!(!c1);
    assert_eq!(
        s1,
        json!({
            "counters": { "7:t1": [100_000_000, 50_000_000, 1_793_750_400.0, "2026-11-01T00:00:00Z"] },
            "last_checked_at": "2026-11-04T00:00:00+00:00",
            "last_country": "ES",
            "last_exit_ip": "81.61.1.9",
            "used_bytes": 150_000_000
        })
    );
    s = s1;

    // Step 2: normal delta
    let (s2, c2) = proxy_caps::account(
        &s,
        &defn,
        7,
        &[mk(
            300_000_000,
            100_000_000,
            "t1",
            "2026-11-01T00:00:00Z",
            "81.61.1.9",
            "ES",
        )],
        1_793_750_460.0,
    );
    assert!(!c2);
    assert_eq!(
        s2,
        json!({
            "counters": { "7:t1": [300_000_000, 100_000_000, 1_793_750_460.0, "2026-11-01T00:00:00Z"] },
            "last_checked_at": "2026-11-04T00:01:00+00:00",
            "last_country": "ES",
            "last_exit_ip": "81.61.1.9",
            "used_bytes": 400_000_000
        })
    );
    s = s2;

    // Step 3: counter restart (rx went backwards) + new tunnel t2 with private IP (ignored for exit_ip)
    let (s3, c3) = proxy_caps::account(
        &s,
        &defn,
        7,
        &[
            mk(
                200_000_000,
                50_000_000,
                "t1",
                "2026-11-01T00:00:00Z",
                "81.61.1.9",
                "ES",
            ),
            mk(
                100_000_000,
                0,
                "t2",
                "2026-11-01T01:00:00Z",
                "10.0.0.1",
                "ES",
            ),
        ],
        1_793_750_520.0,
    );
    assert!(!c3);
    assert_eq!(
        s3,
        json!({
            "counters": {
                "7:t1": [200_000_000, 50_000_000, 1_793_750_520.0, "2026-11-01T00:00:00Z"],
                "7:t2": [100_000_000, 0, 1_793_750_520.0, "2026-11-01T01:00:00Z"]
            },
            "last_checked_at": "2026-11-04T00:02:00+00:00",
            "last_country": "ES",
            "last_exit_ip": "81.61.1.9",
            "used_bytes": 750_000_000
        })
    );
    s = s3;

    // Step 4: t2 restarted with higher counter (new started_at) -> crosses 900 MB!
    let (s4, c4) = proxy_caps::account(
        &s,
        &defn,
        7,
        &[
            mk(
                200_000_000,
                50_000_000,
                "t1",
                "2026-11-01T00:00:00Z",
                "81.61.1.9",
                "ES",
            ),
            mk(
                200_000_000,
                0,
                "t2",
                "2026-11-01T02:00:00Z",
                "81.61.1.9",
                "ES",
            ),
        ],
        1_793_750_580.0,
    );
    assert!(c4);
    assert_eq!(
        s4,
        json!({
            "cap_reason": "Home Proxy reached 90% of its 1 GB cap on 2026-11-04; it resets on day 15 of the month",
            "capped_at": "2026-11-04T00:03:00+00:00",
            "counters": {
                "7:t1": [200_000_000, 50_000_000, 1_793_750_580.0, "2026-11-01T00:00:00Z"],
                "7:t2": [200_000_000, 0, 1_793_750_580.0, "2026-11-01T02:00:00Z"]
            },
            "last_checked_at": "2026-11-04T00:03:00+00:00",
            "last_country": "ES",
            "last_exit_ip": "81.61.1.9",
            "used_bytes": 950_000_000
        })
    );
    s = s4;

    // Step 5: reading while already capped -> crossed is false
    let (s5, c5) = proxy_caps::account(
        &s,
        &defn,
        7,
        &[mk(
            250_000_000,
            50_000_000,
            "t1",
            "2026-11-01T00:00:00Z",
            "81.61.1.9",
            "ES",
        )],
        1_793_750_640.0,
    );
    assert!(!c5);
    assert_eq!(s5["used_bytes"], 1_000_000_000);
    assert_eq!(s5["capped_at"], "2026-11-04T00:03:00+00:00");
    s = s5;

    // Step 6: owner raises cap to 2 GB -> lifts stop, keeps used_bytes & counters
    let defn2 = json!({
        "name": "Home Proxy",
        "cap_gb": 2,
        "cap_threshold_pct": 90,
        "reset_day": 15,
    });
    let (s6, release) = proxy_caps::cap_change(
        &defn,
        &defn2,
        &s,
        NaiveDate::from_ymd_opt(2026, 11, 4).unwrap(),
    );
    assert!(release);
    assert!(s6.get("capped_at").is_none());
    assert!(s6.get("cap_reason").is_none());
    assert_eq!(s6["used_bytes"], 1_000_000_000);
    s = s6;

    // Step 7: reset day -> zeros used_bytes, keeps counters
    let s7 = proxy_caps::reset_state(&s, NaiveDate::from_ymd_opt(2026, 11, 15).unwrap());
    assert_eq!(s7["used_bytes"], 0);
    assert_eq!(s7["period_start"], "2026-11-15");
    assert!(s7["counters"]["7:t1"].is_array());
    s = s7;

    // Step 8: first reading after reset -> only delta counts
    let (s8, c8) = proxy_caps::account(
        &s,
        &defn2,
        7,
        &[mk(
            260_000_000,
            60_000_000,
            "t1",
            "2026-11-01T00:00:00Z",
            "81.61.1.9",
            "ES",
        )],
        1_794_700_800.0,
    );
    assert!(!c8);
    assert_eq!(s8["used_bytes"], 20_000_000);
    assert_eq!(s8["last_checked_at"], "2026-11-15T00:00:00+00:00");
}

#[test]
fn accounting_edge_cases_match_3x() {
    let defn = capped_def("P", 1.0, 90, Some(1));
    let e = |rx: i64, tx: i64| {
        json!({
            "tunnel_container_id": "t1",
            "net_rx_bytes": rx,
            "net_tx_bytes": tx,
            "tunnel_started_at": "2026-11-01T00:00:00Z",
        })
    };

    // Two workers never share a baseline.
    let (s, _) = proxy_caps::account(&json!({}), &defn, 7, &[e(1000, 0)], 100.0);
    let (s, _) = proxy_caps::account(&s, &defn, 8, &[e(5000, 0)], 110.0);
    assert_eq!(s["used_bytes"], 6000);
    let (s, _) = proxy_caps::account(&s, &defn, 8, &[e(5500, 0)], 170.0);
    assert_eq!(s["used_bytes"], 6500);

    // Baseline survives 7-day outage, pruned after 31 days.
    let (s, _) = proxy_caps::account(&json!({}), &defn, 7, &[e(1000, 0)], 100.0);
    let (s, _) = proxy_caps::account(&s, &defn, 7, &[e(4000, 0)], 100.0 + 7.0 * 86_400.0);
    assert_eq!(s["used_bytes"], 4000);
    let (s, _) = proxy_caps::account(&s, &defn, 7, &[], 100.0 + 39.0 * 86_400.0);
    assert_eq!(s["counters"], json!({}));

    // No cap never crosses.
    let uncapped = json!({ "name": "P", "cap_gb": null });
    let (s, _) = proxy_caps::account(&json!({}), &uncapped, 7, &[e(0, 0)], 100.0);
    let (_, crossed) = proxy_caps::account(&s, &uncapped, 7, &[e(1_000_000_000_000, 0)], 160.0);
    assert!(!crossed);

    // Missing / negative / bool counters skipped.
    let (s, _) = proxy_caps::account(
        &json!({}),
        &defn,
        7,
        &[
            json!({ "tunnel_container_id": "t1", "net_rx_bytes": -1, "net_tx_bytes": 10 }),
            json!({ "tunnel_container_id": "t1", "net_rx_bytes": true, "net_tx_bytes": 10 }),
            json!({ "tunnel_container_id": "", "net_rx_bytes": 10, "net_tx_bytes": 10 }),
        ],
        100.0,
    );
    assert_eq!(s["used_bytes"], 0);
}

// ---------------------------------------------------------------------------
// 2. End-to-end heartbeat, worker stop, bell, alert, push, and concurrency tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unrecorded_worker_cannot_spend_or_cap_proxy() {
    let env = setup_server();
    let stops = Arc::new(AtomicUsize::new(0));
    let stops_c = stops.clone();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(move || {
            let stops_c = stops_c.clone();
            async move {
                stops_c.fetch_add(1, Ordering::SeqCst);
                Json(json!({ "status": "stopped", "was_running": true }))
            }
        }),
    ))
    .await;

    let pid = 101;
    seed_worker(
        &env.store,
        1,
        "w-unrec",
        "box-unrec",
        &format!("http://{addr}"),
        "fixture-wk-101",
    );
    seed_proxy(
        &env.store,
        pid,
        capped_def("UnrecProxy", 1.0, 90, Some(1)),
        json!({}),
    );
    // No proxied_copies row for worker 1!

    let (status, _) = send_heartbeat(
        &env.app,
        "w-unrec",
        "box-unrec",
        &format!("http://{addr}"),
        "fixture-wk-101",
        json!([entry(
            pid,
            "earnfm",
            "t1",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let state = read_proxy_state(&env.store, pid);
    assert_eq!(state["used_bytes"], 0);
    assert!(state.get("capped_at").is_none());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(stops.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn crossing_stops_all_workers_marks_only_running_and_reset_starts_only_cap_stopped() {
    let env = setup_server();
    let w1_calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let w2_calls = Arc::new(Mutex::new(Vec::<String>::new()));

    let c1 = w1_calls.clone();
    let addr1 = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post({
                    let c1 = c1.clone();
                    move |Path((slug, pid)): Path<(String, i64)>| {
                        let c1 = c1.clone();
                        async move {
                            c1.lock().unwrap().push(format!("stop:{slug}:{pid}"));
                            Json(json!({ "status": "stopped", "was_running": true }))
                        }
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(move |Path((slug, pid)): Path<(String, i64)>| {
                    let c1 = c1.clone();
                    async move {
                        c1.lock().unwrap().push(format!("start:{slug}:{pid}"));
                        Json(json!({ "status": "started" }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}",
                delete(|| async {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({ "detail": "still removing" })),
                    )
                }),
            ),
    )
    .await;

    let c2 = w2_calls.clone();
    let addr2 = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post({
                    let c2 = c2.clone();
                    move |Path((slug, pid)): Path<(String, i64)>| {
                        let c2 = c2.clone();
                        async move {
                            c2.lock().unwrap().push(format!("stop:{slug}:{pid}"));
                            // Worker 2's copy was already stopped by the owner!
                            Json(json!({ "status": "stopped", "was_running": false }))
                        }
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(move |Path((slug, pid)): Path<(String, i64)>| {
                    let c2 = c2.clone();
                    async move {
                        c2.lock().unwrap().push(format!("start:{slug}:{pid}"));
                        Json(json!({ "status": "started" }))
                    }
                }),
            ),
    )
    .await;

    let pid = 102;
    seed_worker(
        &env.store,
        11,
        "w11",
        "box11",
        &format!("http://{addr1}"),
        "fixture-wk-11",
    );
    seed_worker(
        &env.store,
        12,
        "w12",
        "box12",
        &format!("http://{addr2}"),
        "fixture-wk-12",
    );
    seed_proxy(
        &env.store,
        pid,
        capped_def("SharedProxy", 1.0, 90, Some(1)),
        json!({}),
    );
    seed_copy(&env.store, pid, 11, "earnfm", false, None);
    seed_copy(&env.store, pid, 12, "pawns", false, None);
    // A copy being removed must never be started again.
    seed_copy(
        &env.store,
        pid,
        11,
        "traffmonetizer",
        true,
        Some("2026-11-01T00:00:00Z"),
    );

    let (status, _) = send_heartbeat(
        &env.app,
        "w11",
        "box11",
        &format!("http://{addr1}"),
        "fixture-wk-11",
        json!([entry(
            pid,
            "earnfm",
            "t11",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Both workers got a stop call, and the server handled both answers.
    wait_for_cap_round(&env.store, pid).await;
    assert!(!w1_calls.lock().unwrap().is_empty());
    assert!(!w2_calls.lock().unwrap().is_empty());

    // Worker 1's running copy was marked stopped_by_cap=1; worker 2's owner-stopped copy stays 0.
    assert!(read_copy_stopped_by_cap(&env.store, pid, 11, "earnfm"));
    assert!(!read_copy_stopped_by_cap(&env.store, pid, 12, "pawns"));

    // Bell reports proxy_cap alert.
    let (bell_status, bell) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::GET,
        "/api/collector-alerts",
        None,
    )
    .await;
    assert_eq!(bell_status, StatusCode::OK);
    let cap_alerts: Vec<&Value> = bell["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["kind"] == "proxy_cap")
        .collect();
    assert_eq!(cap_alerts.len(), 1);
    assert_eq!(cap_alerts[0]["platform"], "SharedProxy");
    assert!(
        cap_alerts[0]["error"]
            .as_str()
            .unwrap()
            .contains("stopped every copy")
    );

    // Reset usage: starts ONLY worker 1's earnfm (not worker 2's owner-stopped pawns, not removing traffmonetizer).
    let (rst_status, rst) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{pid}/reset-usage"),
        None,
    )
    .await;
    assert_eq!(rst_status, StatusCode::OK);
    assert_eq!(rst["started"], json!(["earnfm on worker 11"]));
    assert!(!read_copy_stopped_by_cap(&env.store, pid, 11, "earnfm"));
    assert!(
        !w2_calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("start:")),
        "owner-stopped copy on worker 2 must stay stopped"
    );
    assert!(
        !w1_calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("start:") && c.contains("traffmonetizer")),
        "removing copy must never be started"
    );
}

#[tokio::test]
async fn failed_stop_shows_unstopped_in_bell_and_retries_on_next_heartbeat() {
    let env = setup_server();
    let fail_once = Arc::new(AtomicBool::new(true));
    let stop_count = Arc::new(AtomicUsize::new(0));

    let f = fail_once.clone();
    let sc = stop_count.clone();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(move || {
            let f = f.clone();
            let sc = sc.clone();
            async move {
                sc.fetch_add(1, Ordering::SeqCst);
                if f.swap(false, Ordering::SeqCst) {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({ "detail": "Worker offline" })),
                    )
                } else {
                    (
                        StatusCode::OK,
                        Json(json!({ "status": "stopped", "was_running": true })),
                    )
                }
            }
        }),
    ))
    .await;

    let pid = 103;
    seed_worker(
        &env.store,
        13,
        "w13",
        "pi-office",
        &format!("http://{addr}"),
        "fixture-wk-13",
    );
    seed_proxy(
        &env.store,
        pid,
        capped_def("RetryProxy", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 13, "earnfm", false, None);

    // Heartbeat 1 crosses cap, worker returns 503 on stop.
    let (status, _) = send_heartbeat(
        &env.app,
        "w13",
        "pi-office",
        &format!("http://{addr}"),
        "fixture-wk-13",
        json!([entry(
            pid,
            "earnfm",
            "t13",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    wait_until(|| !proxy_caps::unstopped_copies(&env.store, pid).is_empty()).await;

    // Bell shows unstopped message naming copy and worker.
    let (_, bell1) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::GET,
        "/api/collector-alerts",
        None,
    )
    .await;
    let err1 = bell1["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "proxy_cap")
        .unwrap()["error"]
        .as_str()
        .unwrap();
    assert!(err1.contains("Could not stop yet"), "got: {err1}");
    assert!(err1.contains("earnfm on pi-office"), "got: {err1}");

    // Heartbeat 2 still reports copy running -> retries stop -> succeeds -> bell clears unstopped.
    let (status, _) = send_heartbeat(
        &env.app,
        "w13",
        "pi-office",
        &format!("http://{addr}"),
        "fixture-wk-13",
        json!([entry(
            pid,
            "earnfm",
            "t13",
            960_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    wait_until(|| {
        stop_count.load(Ordering::SeqCst) == 2
            && proxy_caps::unstopped_copies(&env.store, pid).is_empty()
    })
    .await;

    let (_, bell2) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::GET,
        "/api/collector-alerts",
        None,
    )
    .await;
    let err2 = bell2["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "proxy_cap")
        .unwrap()["error"]
        .as_str()
        .unwrap();
    assert!(err2.contains("stopped every copy"), "got: {err2}");
}

#[tokio::test]
async fn proxy_lock_not_held_during_worker_stop_and_lift_restarts_copy() {
    let env = setup_server();
    let stop_entered = Arc::new(Notify::new());
    let allow_stop_finish = Arc::new(Notify::new());
    let restarted = Arc::new(AtomicBool::new(false));

    let entered_c = stop_entered.clone();
    let finish_c = allow_stop_finish.clone();
    let restarted_c = restarted.clone();
    let addr = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post(move || {
                    let entered_c = entered_c.clone();
                    let finish_c = finish_c.clone();
                    async move {
                        entered_c.notify_one();
                        finish_c.notified().await;
                        Json(json!({ "status": "stopped", "was_running": true }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(move |Json(body): Json<Value>| {
                    let restarted_c = restarted_c.clone();
                    async move {
                        assert_eq!(body["unless_tripped"], json!(true));
                        restarted_c.store(true, Ordering::SeqCst);
                        Json(json!({ "status": "started" }))
                    }
                }),
            ),
    )
    .await;

    let pid = 104;
    seed_worker(
        &env.store,
        14,
        "w14",
        "box14",
        &format!("http://{addr}"),
        "fixture-wk-14",
    );
    seed_proxy(
        &env.store,
        pid,
        capped_def("LockProxy", 1.0, 90, Some(1)),
        json!({}),
    );
    seed_copy(&env.store, pid, 14, "earnfm", false, None);

    // Heartbeat crosses cap and enters worker /stop (which blocks on allow_stop_finish).
    let (status, _) = send_heartbeat(
        &env.app,
        "w14",
        "box14",
        &format!("http://{addr}"),
        "fixture-wk-14",
        json!([entry(
            pid,
            "earnfm",
            "t14",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(2), stop_entered.notified())
        .await
        .expect("worker stop should be called");

    // While /stop is in flight, PATCH /api/proxies/{pid} (which acquires the proxy lock)
    // must complete immediately without blocking, and lifts the cap by raising cap_gb to 5.
    let (patch_status, _) = tokio::time::timeout(
        Duration::from_secs(2),
        req_json(
            &env.app,
            &env.owner_cookie,
            Method::PATCH,
            &format!("/api/proxies/{pid}"),
            Some(json!({ "cap_gb": 5 })),
        ),
    )
    .await
    .expect("PATCH must not block on worker /stop");
    assert_eq!(patch_status, StatusCode::OK);

    // Release /stop: server sees cap was lifted while stop ran -> restarts copy with unless_tripped: true.
    allow_stop_finish.notify_one();
    wait_until(|| {
        restarted.load(Ordering::SeqCst) && !read_copy_stopped_by_cap(&env.store, pid, 14, "earnfm")
    })
    .await;
}

#[tokio::test]
async fn concurrent_heartbeats_count_once_and_send_one_stop() {
    let env = setup_server();
    let stop_count = Arc::new(AtomicUsize::new(0));
    let sc = stop_count.clone();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(move || {
            let sc = sc.clone();
            async move {
                sc.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(80)).await;
                Json(json!({ "status": "stopped", "was_running": true }))
            }
        }),
    ))
    .await;

    let pid = 105;
    seed_worker(
        &env.store,
        15,
        "w15",
        "box15",
        &format!("http://{addr}"),
        "fixture-wk-15",
    );
    seed_proxy(
        &env.store,
        pid,
        capped_def("RaceProxy", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 15, "earnfm", false, None);

    let payload = json!([entry(
        pid,
        "earnfm",
        "t15",
        950_000_000,
        0,
        "2026-11-01T00:00:00Z",
        "running",
        "running"
    )]);
    let url = format!("http://{addr}");
    let (r1, r2) = tokio::join!(
        send_heartbeat(
            &env.app,
            "w15",
            "box15",
            &url,
            "fixture-wk-15",
            payload.clone()
        ),
        send_heartbeat(&env.app, "w15", "box15", &url, "fixture-wk-15", payload),
    );
    assert_eq!(r1.0, StatusCode::OK);
    assert_eq!(r2.0, StatusCode::OK);

    // Traffic counted once (950_000_000, not 1_900_000_000).
    let state = read_proxy_state(&env.store, pid);
    assert_eq!(state["used_bytes"], 950_000_000);

    // Only one stop sent despite two concurrent heartbeats.
    wait_for_cap_round(&env.store, pid).await;
    assert!(read_copy_stopped_by_cap(&env.store, pid, 15, "earnfm"));
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(stop_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn upgrade_from_3x_continues_from_stored_state_without_recounting() {
    let env = setup_server();
    let addr = spawn_mock(Router::new()).await;
    let pid = 106;
    seed_worker(
        &env.store,
        16,
        "w16",
        "box16",
        &format!("http://{addr}"),
        "fixture-wk-16",
    );
    // State as persisted by CashPilot 3.x before upgrade.
    let now_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    seed_proxy(
        &env.store,
        pid,
        capped_def("UpgradeProxy", 1.0, 90, Some(1)),
        json!({
            "used_bytes": 500_000_000,
            "period_start": "2026-11-01",
            "counters": {
                "16:t16": [400_000_000, 100_000_000, now_ts - 60.0, "2026-11-01T00:00:00Z"]
            }
        }),
    );
    seed_copy(&env.store, pid, 16, "earnfm", false, None);

    // First heartbeat after upgrade reports +10 MB on rx -> total must be 510 MB, not 1010 MB!
    let (status, _) = send_heartbeat(
        &env.app,
        "w16",
        "box16",
        &format!("http://{addr}"),
        "fixture-wk-16",
        json!([entry(
            pid,
            "earnfm",
            "t16",
            410_000_000,
            100_000_000,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let state = read_proxy_state(&env.store, pid);
    assert_eq!(state["used_bytes"], 510_000_000);
    assert!(state.get("capped_at").is_none());
}

#[tokio::test]
async fn capped_proxy_stops_unrecorded_running_copy_and_leaves_stopped_alone() {
    let env = setup_server();
    let stopped = Arc::new(Mutex::new(Vec::<String>::new()));
    let sc = stopped.clone();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(move |Path((slug, pid)): Path<(String, i64)>| {
            let sc = sc.clone();
            async move {
                sc.lock().unwrap().push(format!("{slug}:{pid}"));
                Json(json!({ "status": "stopped", "was_running": true }))
            }
        }),
    ))
    .await;

    let pid = 107;
    seed_worker(
        &env.store,
        17,
        "w17",
        "box17",
        &format!("http://{addr}"),
        "fixture-wk-17",
    );
    seed_proxy(
        &env.store,
        pid,
        capped_def("AlreadyCapped", 1.0, 90, None),
        json!({ "used_bytes": 950_000_000, "capped_at": "2026-11-04T00:00:00+00:00", "cap_reason": "AlreadyCapped reached 90%" }),
    );

    // Unrecorded stopped copy -> left alone.
    let (s1, _) = send_heartbeat(
        &env.app,
        "w17",
        "box17",
        &format!("http://{addr}"),
        "fixture-wk-17",
        json!([entry(
            pid,
            "pawns",
            "t17a",
            500,
            0,
            "2026-11-01T00:00:00Z",
            "exited",
            "exited"
        )]),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(stopped.lock().unwrap().is_empty());

    // Unrecorded running copy -> stopped anyway while capped!
    let (s2, _) = send_heartbeat(
        &env.app,
        "w17",
        "box17",
        &format!("http://{addr}"),
        "fixture-wk-17",
        json!([entry(
            pid,
            "earnfm",
            "t17b",
            500,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(s2, StatusCode::OK);
    wait_until(|| stopped.lock().unwrap().as_slice() == ["earnfm:107"]).await;
}

#[tokio::test]
async fn cap_alert_uses_owner_language() {
    let env = setup_server();
    env.store.set_background_locale("es").unwrap();

    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(|| async { Json(json!({ "status": "stopped", "was_running": true })) }),
    ))
    .await;

    let pid = 108;
    seed_worker(
        &env.store,
        18,
        "w18",
        "box18",
        &format!("http://{addr}"),
        "fixture-wk-18",
    );
    seed_proxy(
        &env.store,
        pid,
        capped_def("ProxyES", 1.0, 90, Some(1)),
        json!({}),
    );
    seed_copy(&env.store, pid, 18, "earnfm", false, None);

    let (status, _) = send_heartbeat(
        &env.app,
        "w18",
        "box18",
        &format!("http://{addr}"),
        "fixture-wk-18",
        json!([entry(
            pid,
            "earnfm",
            "t18",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    wait_until(|| {
        env.store.with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'proxy_cap' AND subject = ?1",
                [pid.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        }) > 0
    })
    .await;

    let msg: String = env.store.with_connection(|c| {
        c.query_row(
            "SELECT message FROM alerts WHERE kind = 'proxy_cap' AND subject = ?1",
            [pid.to_string()],
            |r| r.get(0),
        )
        .unwrap()
    });
    // Spanish translation of `alert.proxy_cap.stopped`:
    // "{reason}. CashPilotClub detuvo todas las copias que funcionan a través de este proxy."
    assert!(
        msg.contains("detuvo todas las copias"),
        "expected Spanish owner alert, got: {msg}"
    );
}

#[tokio::test]
async fn durable_false_still_marks_and_404_gone_clears_unstopped() {
    let env = setup_server();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(|Path((slug, pid)): Path<(String, i64)>| async move {
            if slug == "goneapp" {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "detail": format!("No proxied copy of {slug} through proxy {pid} on this worker")
                    })),
                )
            } else {
                (
                    StatusCode::OK,
                    Json(json!({
                        "status": "stopped",
                        "was_running": true,
                        "durable": false,
                        "warning": "stopped, but maybe not durable"
                    })),
                )
            }
        }),
    ))
    .await;

    let pid = 109;
    seed_worker(
        &env.store,
        19,
        "w19",
        "box19",
        &format!("http://{addr}"),
        "fixture-wk-19",
    );
    seed_proxy(
        &env.store,
        pid,
        capped_def("DurableProxy", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 19, "earnfm", false, None);
    seed_copy(&env.store, pid, 19, "goneapp", false, None);

    let (status, _) = send_heartbeat(
        &env.app,
        "w19",
        "box19",
        &format!("http://{addr}"),
        "fixture-wk-19",
        json!([entry(
            pid,
            "earnfm",
            "t19",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    wait_for_cap_round(&env.store, pid).await;
    assert!(read_copy_stopped_by_cap(&env.store, pid, 19, "earnfm"));
    assert!(
        proxy_caps::unstopped_copies(&env.store, pid).is_empty(),
        "404 gone copy must not stay in unstopped list"
    );
}

// ---------------------------------------------------------------------------
// 3. Review finding regression tests & break coverage
// ---------------------------------------------------------------------------

#[tokio::test]
async fn finding1_heartbeat_does_not_block_while_routed_deploy_waits() {
    let env = setup_server();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(|| async { Json(json!({ "status": "stopped", "was_running": true })) }),
    ))
    .await;
    let url = format!("http://{addr}");

    let pid = 201;
    seed_worker(&env.store, 21, "w21", "box21", &url, "fixture-wk-21");
    seed_worker(&env.store, 22, "w22", "box22", &url, "fixture-wk-22");
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET last_heartbeat = datetime('now'), system_info = ?1 WHERE id = 21",
            [json!({
                "os": "Linux",
                "docker_available": true,
                "containers_listed": true,
                "proxied_listed": true,
                "proxied": [],
                "features": [
                    "instances",
                    "proxy_tunnel",
                    "route_at_deploy",
                    "proxied_isolation",
                    "proxied_if_running",
                    "deploy_deadline",
                    "checked_deploy"
                ]
            })
            .to_string()],
        )
        .unwrap();
    });
    seed_proxy(
        &env.store,
        pid,
        capped_def("DeployWaitProxy", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 22, "earnfm", false, None);

    // Baseline heartbeat succeeds immediately.
    let (s0, _) = send_heartbeat(
        &env.app,
        "w22",
        "box22",
        &url,
        "fixture-wk-22",
        json!([entry(
            pid,
            "earnfm",
            "t22",
            1_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(s0, StatusCode::OK);

    // Hold deploy lock for honeygain on worker 21, then start a routed deploy through `pid`
    // (which waits on that deploy lock while holding the proxy lock in `routed.rs`).
    let other_deploy =
        cashpilot_server::deployment_forget::acquire_deploy_lock_waiting("honeygain", Some(21))
            .await
            .unwrap();
    let (app_c, cookie_c) = (env.app.clone(), env.owner_cookie.clone());
    let dep = tokio::spawn(async move {
        req_json(
            &app_c,
            &cookie_c,
            Method::POST,
            "/api/deploy/honeygain?worker_id=21",
            Some(json!({
                "env": {
                    "HONEYGAIN_EMAIL": "fixture@example.com",
                    "HONEYGAIN_PASSWORD": "fixture"
                },
                "route": pid,
                "route_acknowledged": ["account_risk", "reduced_isolation"]
            })),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !dep.is_finished(),
        "routed deploy must still be waiting on deploy lock"
    );

    // Worker 22's heartbeat must NOT block behind the waiting routed deploy.
    let hb = tokio::time::timeout(
        Duration::from_secs(3),
        send_heartbeat(
            &env.app,
            "w22",
            "box22",
            &url,
            "fixture-wk-22",
            json!([entry(
                pid,
                "earnfm",
                "t22",
                950_000_000,
                0,
                "2026-11-01T00:00:00Z",
                "running",
                "running"
            )]),
        ),
    )
    .await;
    drop(other_deploy);
    let _ = tokio::time::timeout(Duration::from_secs(3), dep).await;

    let (status, _) = hb.expect("heartbeat must not block while a routed deploy waits");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read_proxy_state(&env.store, pid)["used_bytes"], 950_000_000);
}

#[tokio::test]
async fn finding2_ntfy_push_encodes_non_ascii_title() {
    let pushed = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let pushed_c = pushed.clone();
    let ntfy_addr = spawn_mock(Router::new().fallback(
        move |headers: axum::http::HeaderMap, body: String| {
            let pushed_c = pushed_c.clone();
            async move {
                let title = headers
                    .get("title")
                    .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                    .unwrap_or_default();
                let refused = body.contains("Refused push");
                pushed_c.lock().unwrap().push((title, body));
                if refused {
                    StatusCode::INTERNAL_SERVER_ERROR
                } else {
                    StatusCode::OK
                }
            }
        },
    ))
    .await;
    let worker_addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(|| async { Json(json!({ "status": "stopped", "was_running": true })) }),
    ))
    .await;
    let worker_url = format!("http://{worker_addr}");

    // SAFETY: test-only env var for ntfy push endpoint; restored before return.
    let prev = std::env::var("CASHPILOT_NTFY_URL").ok();
    unsafe { std::env::set_var("CASHPILOT_NTFY_URL", format!("http://{ntfy_addr}/cap")) };

    let env = setup_server();
    let pid = 202;
    seed_worker(&env.store, 23, "w23", "box23", &worker_url, "fixture-wk-23");
    seed_proxy(
        &env.store,
        pid,
        capped_def("Salón 日本", 1.0, 90, Some(5)),
        json!({}),
    );
    seed_copy(&env.store, pid, 23, "earnfm", false, None);

    let (status, _) = send_heartbeat(
        &env.app,
        "w23",
        "box23",
        &worker_url,
        "fixture-wk-23",
        json!([entry(
            pid,
            "earnfm",
            "t23",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let got_push = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if pushed
                .lock()
                .unwrap()
                .iter()
                .any(|(_, b)| b.contains("Salón 日本"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;

    // A push the service answers with an error did not arrive: its alert is freed again.
    seed_proxy(
        &env.store,
        203,
        capped_def("Refused push", 1.0, 90, Some(5)),
        json!({}),
    );
    seed_copy(&env.store, 203, 23, "earnfm", false, None);
    let (status, _) = send_heartbeat(
        &env.app,
        "w23",
        "box23",
        &worker_url,
        "fixture-wk-23",
        json!([entry(
            203,
            "earnfm",
            "t203",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let freed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let sent = pushed
                .lock()
                .unwrap()
                .iter()
                .any(|(_, b)| b.contains("Refused push"));
            let rows: i64 = env.store.with_connection(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM alerts WHERE kind = 'proxy_cap' AND subject = '203'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            });
            if sent && rows == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;

    unsafe {
        match prev {
            Some(v) => std::env::set_var("CASHPILOT_NTFY_URL", v),
            None => std::env::remove_var("CASHPILOT_NTFY_URL"),
        }
    }

    got_push.expect("non-ASCII ntfy push title must be delivered");
    freed.expect("a push answered with an error must not count as delivered");
    let items = pushed.lock().unwrap();
    assert!(
        items
            .iter()
            .any(|(t, b)| t.starts_with("=?utf-8?B?") && b.contains("Salón 日本")),
        "expected RFC 2047 encoded Title header and body mentioning proxy, got: {items:?}"
    );
}

#[tokio::test]
async fn finding3_gone_404_recognized_when_login_word_in_text() {
    let env = setup_server();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(|Path((slug, pid)): Path<(String, i64)>| async move {
            (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "detail": format!("No proxied copy of {slug} through proxy {pid} on this worker")
                })),
            )
        }),
    ))
    .await;
    let url = format!("http://{addr}");

    let pid = 203;
    seed_worker(&env.store, 24, "w24", "box24", &url, "fixture-wk-24");
    let mut def = capped_def("GoneLoginProxy", 1.0, 90, None);
    def["username"] = json!("proxy");
    def["password"] = json!("fixture");
    seed_proxy(&env.store, pid, def, json!({}));
    seed_copy(&env.store, pid, 24, "earnfm", false, None);

    let (status, _) = send_heartbeat(
        &env.app,
        "w24",
        "box24",
        &url,
        "fixture-wk-24",
        json!([entry(
            pid,
            "earnfm",
            "t24",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    wait_until(|| {
        env.store.with_connection(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM alerts WHERE kind = 'proxy_cap' AND subject = ?1",
                [pid.to_string()],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        }) == 1
    })
    .await;
    assert!(
        proxy_caps::unstopped_copies(&env.store, pid).is_empty(),
        "404 gone must be recognized before login masking"
    );
}

#[test]
fn finding4_ipv6_exit_ip_filtering_matches_3x() {
    let defn = capped_def("IPv6Proxy", 1.0, 90, None);
    let check = |ip: &str| {
        let (st, _) = proxy_caps::account(
            &json!({}),
            &defn,
            7,
            &[json!({
                "tunnel_container_id": "t1",
                "net_rx_bytes": 100,
                "net_tx_bytes": 0,
                "exit_ip": ip,
                "exit_country": "ES",
            })],
            100.0,
        );
        st.get("last_exit_ip")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };

    // Must be rejected (matching 3.x egress.public_ip).
    for rejected in [
        "2002::1",
        "2002:c0a8:0101::1",
        "2001::1",
        "2001:2::1",
        "2001:10::1",
        "2001:db8::1",
        "3fff::1",
        "fec0::1",
        "64:ff9b::1.2.3.4",
        "64:ff9b:1::1",
        "100::1",
        "fc00::1",
        "fe80::1",
        "::1",
        "::",
        "ff02::1",
    ] {
        assert_eq!(check(rejected), None, "expected {rejected} to be rejected");
    }

    // Must be accepted (matching 3.x egress.public_ip, including Python _private_networks_exceptions and 4000::/5f00::).
    for accepted in [
        "2606:4700:4700::1111",
        "2001:1::1",
        "2001:1::2",
        "2001:3::1",
        "2001:4:112::1",
        "2001:20::1",
        "2001:30::1",
        "4000::1",
        "5f00::1",
    ] {
        assert_eq!(
            check(accepted).as_deref(),
            Some(accepted),
            "expected {accepted} to be accepted"
        );
    }
}

#[tokio::test]
async fn finding5_removing_copy_not_restarted_when_cap_lifts_during_stop() {
    let env = setup_server();
    let stop_entered = Arc::new(Notify::new());
    let allow_stop = Arc::new(Notify::new());
    let start_calls = Arc::new(AtomicUsize::new(0));

    let entered_c = stop_entered.clone();
    let allow_c = allow_stop.clone();
    let starts_c = start_calls.clone();
    let addr = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post(move || {
                    let entered_c = entered_c.clone();
                    let allow_c = allow_c.clone();
                    async move {
                        entered_c.notify_one();
                        allow_c.notified().await;
                        Json(json!({ "status": "stopped", "was_running": true }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(move || {
                    let starts_c = starts_c.clone();
                    async move {
                        starts_c.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "status": "started" }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}",
                delete(|| async {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({ "detail": "still removing" })),
                    )
                }),
            ),
    )
    .await;
    let url = format!("http://{addr}");

    let pid = 205;
    seed_worker(&env.store, 25, "w25", "box25", &url, "fixture-wk-25");
    seed_proxy(
        &env.store,
        pid,
        capped_def("RemProxy", 1.0, 90, None),
        json!({}),
    );
    seed_copy(
        &env.store,
        pid,
        25,
        "earnfm",
        false,
        Some("2026-12-25 00:00:00"),
    );

    let (status, _) = send_heartbeat(
        &env.app,
        "w25",
        "box25",
        &url,
        "fixture-wk-25",
        json!([entry(
            pid,
            "earnfm",
            "t25",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(2), stop_entered.notified())
        .await
        .expect("stop should start");

    // Reset lifts the cap while /stop is in flight.
    let (rst_s, _) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{pid}/reset-usage"),
        None,
    )
    .await;
    assert_eq!(rst_s, StatusCode::OK);

    // Let /stop finish; the copy has removing_since set so it must NEVER be restarted.
    allow_stop.notify_one();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        start_calls.load(Ordering::SeqCst),
        0,
        "copy with removing_since must never be restarted when cap lifts mid-stop"
    );
}

#[tokio::test]
async fn break_tunnel_tripped_and_failed_start_after_lift() {
    for (pid, wid, marked_before, code, body, expect_marked) in [
        // An earlier stop without an answer left its mark; the copy runs again after this one.
        (
            208,
            28,
            true,
            StatusCode::OK,
            json!({ "status": "started" }),
            false,
        ),
        (
            206,
            26,
            false,
            StatusCode::CONFLICT,
            json!({ "detail": { "error": "tunnel_tripped", "message": "watchdog held" } }),
            false,
        ),
        (
            207,
            27,
            false,
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "detail": "worker boom" }),
            true,
        ),
    ] {
        let env = setup_server();
        let stop_entered = Arc::new(Notify::new());
        let allow_stop = Arc::new(Notify::new());
        let starts = Arc::new(AtomicUsize::new(0));
        let entered_c = stop_entered.clone();
        let allow_c = allow_stop.clone();
        let starts_c = starts.clone();
        let body_c = body.clone();
        let addr = spawn_mock(
            Router::new()
                .route(
                    "/api/proxied/{slug}/{pid}/stop",
                    post(move || {
                        let entered_c = entered_c.clone();
                        let allow_c = allow_c.clone();
                        async move {
                            entered_c.notify_one();
                            allow_c.notified().await;
                            Json(json!({ "status": "stopped", "was_running": true }))
                        }
                    }),
                )
                .route(
                    "/api/proxied/{slug}/{pid}/start-checked",
                    post(move || {
                        let starts_c = starts_c.clone();
                        let body_c = body_c.clone();
                        async move {
                            starts_c.fetch_add(1, Ordering::SeqCst);
                            (code, Json(body_c))
                        }
                    }),
                ),
        )
        .await;
        let url = format!("http://{addr}");
        seed_worker(
            &env.store,
            wid,
            &format!("w{wid}"),
            &format!("box{wid}"),
            &url,
            &format!("fixture-wk-{wid}"),
        );
        seed_proxy(
            &env.store,
            pid,
            capped_def("LiftErr", 1.0, 90, None),
            json!({}),
        );
        seed_copy(&env.store, pid, wid, "earnfm", marked_before, None);

        send_heartbeat(
            &env.app,
            &format!("w{wid}"),
            &format!("box{wid}"),
            &url,
            &format!("fixture-wk-{wid}"),
            json!([entry(
                pid,
                "earnfm",
                "t1",
                950_000_000,
                0,
                "2026-11-01T00:00:00Z",
                "running",
                "running"
            )]),
        )
        .await;
        tokio::time::timeout(Duration::from_secs(2), stop_entered.notified())
            .await
            .unwrap();
        req_json(
            &env.app,
            &env.owner_cookie,
            Method::POST,
            &format!("/api/proxies/{pid}/reset-usage"),
            None,
        )
        .await;
        if expect_marked {
            forget_early_mark(&env.store, pid, wid, "earnfm");
        }
        allow_stop.notify_one();
        wait_until(|| starts.load(Ordering::SeqCst) == 1).await;
        wait_until(|| read_copy_stopped_by_cap(&env.store, pid, wid, "earnfm") == expect_marked)
            .await;
    }
}

#[tokio::test]
async fn break_omitted_was_running_and_restarting_status_count_as_running() {
    let env = setup_server();
    let stops = Arc::new(AtomicUsize::new(0));
    let sc = stops.clone();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(move || {
            let sc = sc.clone();
            async move {
                sc.fetch_add(1, Ordering::SeqCst);
                // Older worker omits `was_running`.
                Json(json!({ "status": "stopped" }))
            }
        }),
    ))
    .await;
    let url = format!("http://{addr}");

    let pid = 208;
    seed_worker(&env.store, 28, "w28", "box28", &url, "fixture-wk-28");
    seed_proxy(
        &env.store,
        pid,
        capped_def("OldWorker", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 28, "earnfm", false, None);

    // Cross cap -> older worker omits `was_running` -> must still mark stopped_by_cap = 1.
    send_heartbeat(
        &env.app,
        "w28",
        "box28",
        &url,
        "fixture-wk-28",
        json!([entry(
            pid,
            "earnfm",
            "t28",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    wait_for_cap_round(&env.store, pid).await;
    assert_eq!(stops.load(Ordering::SeqCst), 1);
    assert!(read_copy_stopped_by_cap(&env.store, pid, 28, "earnfm"));

    // Later heartbeat with status = "restarting" while already capped -> must stop again!
    send_heartbeat(
        &env.app,
        "w28",
        "box28",
        &url,
        "fixture-wk-28",
        json!([entry(
            pid,
            "earnfm",
            "t28",
            960_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "restarting",
            "exited"
        )]),
    )
    .await;
    wait_until(|| stops.load(Ordering::SeqCst) == 2).await;
}

#[tokio::test]
async fn break_legacy_start_fallback_and_wireguard_old_worker_guard() {
    // 1. Legacy /start fallback when /start-checked returns 405.
    let env = setup_server();
    let stop_entered = Arc::new(Notify::new());
    let allow_stop = Arc::new(Notify::new());
    let legacy_starts = Arc::new(AtomicUsize::new(0));
    let entered_c = stop_entered.clone();
    let allow_c = allow_stop.clone();
    let legacy_c = legacy_starts.clone();
    let addr = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post(move || {
                    let entered_c = entered_c.clone();
                    let allow_c = allow_c.clone();
                    async move {
                        entered_c.notify_one();
                        allow_c.notified().await;
                        Json(json!({ "status": "stopped", "was_running": true }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(|| async {
                    (
                        StatusCode::METHOD_NOT_ALLOWED,
                        Json(json!({ "detail": "Method Not Allowed" })),
                    )
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start",
                post(move || {
                    let legacy_c = legacy_c.clone();
                    async move {
                        legacy_c.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "status": "started" }))
                    }
                }),
            ),
    )
    .await;
    let url = format!("http://{addr}");

    let pid = 209;
    seed_worker(&env.store, 29, "w29", "box29", &url, "fixture-wk-29");
    seed_proxy(
        &env.store,
        pid,
        capped_def("LegacyStart", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 29, "earnfm", false, None);

    send_heartbeat(
        &env.app,
        "w29",
        "box29",
        &url,
        "fixture-wk-29",
        json!([entry(
            pid,
            "earnfm",
            "t29",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), stop_entered.notified())
        .await
        .unwrap();
    req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{pid}/reset-usage"),
        None,
    )
    .await;
    allow_stop.notify_one();
    wait_until(|| legacy_starts.load(Ordering::SeqCst) == 1).await;

    // 2. WireGuard copy must NOT be restarted on a worker lacking `proxy_wireguard` feature.
    let env2 = setup_server();
    let stop_entered2 = Arc::new(Notify::new());
    let allow_stop2 = Arc::new(Notify::new());
    let wg_starts = Arc::new(AtomicUsize::new(0));
    let entered2_c = stop_entered2.clone();
    let allow2_c = allow_stop2.clone();
    let wg_starts_c = wg_starts.clone();
    let addr2 = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post(move || {
                    let entered2_c = entered2_c.clone();
                    let allow2_c = allow2_c.clone();
                    async move {
                        entered2_c.notify_one();
                        allow2_c.notified().await;
                        Json(json!({ "status": "stopped", "was_running": true }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(move || {
                    let wg_starts_c = wg_starts_c.clone();
                    async move {
                        wg_starts_c.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "status": "started" }))
                    }
                }),
            ),
    )
    .await;
    let url2 = format!("http://{addr2}");
    let pid2 = 210;
    // Worker 30 only has `proxy_tunnel`, NOT `proxy_wireguard`.
    seed_worker(&env2.store, 30, "w30", "box30", &url2, "fixture-wk-30");
    let mut wg_def = capped_def("WgProxy", 1.0, 90, None);
    wg_def["kind"] = json!("wireguard");
    seed_proxy(&env2.store, pid2, wg_def, json!({}));
    seed_copy(&env2.store, pid2, 30, "earnfm", false, None);

    send_heartbeat(
        &env2.app,
        "w30",
        "box30",
        &url2,
        "fixture-wk-30",
        json!([entry(
            pid2,
            "earnfm",
            "t30",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), stop_entered2.notified())
        .await
        .unwrap();
    req_json(
        &env2.app,
        &env2.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{pid2}/reset-usage"),
        None,
    )
    .await;
    forget_early_mark(&env2.store, pid2, 30, "earnfm");
    allow_stop2.notify_one();
    wait_until(|| read_copy_stopped_by_cap(&env2.store, pid2, 30, "earnfm")).await;
    assert_eq!(
        wg_starts.load(Ordering::SeqCst),
        0,
        "WireGuard copy must not be started on a worker without proxy_wireguard"
    );
}

#[tokio::test]
async fn break_stop_waits_for_per_copy_lock() {
    let env = setup_server();
    let stop_called = Arc::new(AtomicBool::new(false));
    let sc = stop_called.clone();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(move || {
            let sc = sc.clone();
            async move {
                sc.store(true, Ordering::SeqCst);
                Json(json!({ "status": "stopped", "was_running": true }))
            }
        }),
    ))
    .await;
    let url = format!("http://{addr}");

    let pid = 211;
    seed_worker(&env.store, 31, "w31", "box31", &url, "fixture-wk-31");
    seed_proxy(
        &env.store,
        pid,
        capped_def("CopyLockProxy", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 31, "earnfm", false, None);

    // Hold per-copy lock before sending heartbeat that crosses cap.
    let copy_guard = cashpilot_server_jobs::fleet_state::proxied_copy_lock(pid, 31, "earnfm")
        .lock_owned()
        .await;
    send_heartbeat(
        &env.app,
        "w31",
        "box31",
        &url,
        "fixture-wk-31",
        json!([entry(
            pid,
            "earnfm",
            "t31",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !stop_called.load(Ordering::SeqCst),
        "cap stop must wait while per-copy lock is held"
    );
    drop(copy_guard);
    wait_until(|| stop_called.load(Ordering::SeqCst)).await;
}

#[tokio::test]
async fn break_reset_clears_unstopped_and_deduplicates_concurrent_starts() {
    // 1. Manual reset clears unstopped list (break cm(14)).
    let env = setup_server();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(|| async {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "detail": "Worker offline" })),
            )
        }),
    ))
    .await;
    let url = format!("http://{addr}");
    let pid = 212;
    seed_worker(&env.store, 32, "w32", "box32", &url, "fixture-wk-32");
    seed_proxy(
        &env.store,
        pid,
        capped_def("ClearUnstopped", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 32, "earnfm", false, None);

    send_heartbeat(
        &env.app,
        "w32",
        "box32",
        &url,
        "fixture-wk-32",
        json!([entry(
            pid,
            "earnfm",
            "t32",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    wait_until(|| !proxy_caps::unstopped_copies(&env.store, pid).is_empty()).await;

    let (rst_s, _) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{pid}/reset-usage"),
        None,
    )
    .await;
    assert_eq!(rst_s, StatusCode::OK);
    assert!(
        proxy_caps::unstopped_copies(&env.store, pid).is_empty(),
        "reset must clear unstopped list"
    );

    // 2. Concurrent starts (manual reset + heartbeat retry) send only one start (break cm(15)).
    let env2 = setup_server();
    let start_entered = Arc::new(Notify::new());
    let allow_start = Arc::new(Notify::new());
    let start_count = Arc::new(AtomicUsize::new(0));
    let entered_c = start_entered.clone();
    let allow_c = allow_start.clone();
    let sc = start_count.clone();
    let addr2 = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/start-checked",
        post(move || {
            let entered_c = entered_c.clone();
            let allow_c = allow_c.clone();
            let sc = sc.clone();
            async move {
                sc.fetch_add(1, Ordering::SeqCst);
                entered_c.notify_one();
                allow_c.notified().await;
                // Return 503 so stopped_by_cap stays 1; only `try_begin_cap_start`
                // prevents a concurrent heartbeat retry from sending a second start.
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({ "detail": "worker busy" })),
                )
            }
        }),
    ))
    .await;
    let url2 = format!("http://{addr2}");
    let pid2 = 213;
    seed_worker(&env2.store, 33, "w33", "box33", &url2, "fixture-wk-33");
    seed_proxy(
        &env2.store,
        pid2,
        capped_def("DedupStart", 1.0, 90, None),
        json!({ "used_bytes": 950_000_000, "capped_at": "2026-11-04T00:00:00+00:00", "cap_reason": "r" }),
    );
    seed_copy(&env2.store, pid2, 33, "earnfm", true, None);

    let (app_c, cookie_c) = (env2.app.clone(), env2.owner_cookie.clone());
    let reset_task = tokio::spawn(async move {
        req_json(
            &app_c,
            &cookie_c,
            Method::POST,
            &format!("/api/proxies/{pid2}/reset-usage"),
            None,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), start_entered.notified())
        .await
        .unwrap();

    // While reset's start is in flight, heartbeat reports copy stopped -> must NOT queue a second start!
    send_heartbeat(
        &env2.app,
        "w33",
        "box33",
        &url2,
        "fixture-wk-33",
        json!([entry(
            pid2,
            "earnfm",
            "t33",
            0,
            0,
            "2026-11-01T00:00:00Z",
            "exited",
            "exited"
        )]),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    allow_start.notify_one();
    let (rs, _) = reset_task.await.unwrap();
    assert_eq!(rs, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        start_count.load(Ordering::SeqCst),
        1,
        "concurrent reset and heartbeat retry must send only one start"
    );
}

#[tokio::test]
async fn break_proxy_login_never_reaches_log() {
    if std::env::var_os("_CAPS_LOG_CHILD").is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "break_proxy_login_never_reaches_log",
                "--nocapture",
            ])
            .env("_CAPS_LOG_CHILD", "1")
            .output()
            .expect("spawn child test process");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "child test failed ({}): {stderr}",
            out.status
        );
        assert!(
            stderr.contains("Could not stop earnfm at proxy 214's cap:") && stderr.contains("***"),
            "expected masked stop error in stderr, got: {stderr}"
        );
        assert!(
            !stderr.contains("fixture-user") && !stderr.contains("fixture-pass"),
            "stop error log leaked proxy login: {stderr}"
        );
        assert!(
            stderr.contains("Could not start earnfm again through proxy 216:"),
            "expected masked failed-start error in stderr, got: {stderr}"
        );
        assert!(
            !stderr.contains("fixture-start-user") && !stderr.contains("fixture-start-pass"),
            "failed-start log leaked proxy login: {stderr}"
        );
        return;
    }

    // Scenario A: failed /stop returns 409 containing proxy username & password.
    let env = setup_server();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/stop",
        post(|| async {
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": "dial socks5://fixture-user:fixture-pass@198.51.100.10:1080 failed"
                })),
            )
        }),
    ))
    .await;
    let url = format!("http://{addr}");

    let pid = 214;
    seed_worker(&env.store, 34, "w34", "box34", &url, "fixture-wk-34");
    let mut def = capped_def("MaskProxy", 1.0, 90, None);
    def["username"] = json!("fixture-user");
    def["password"] = json!("fixture-pass");
    seed_proxy(&env.store, pid, def, json!({}));
    seed_copy(&env.store, pid, 34, "earnfm", false, None);

    send_heartbeat(
        &env.app,
        "w34",
        "box34",
        &url,
        "fixture-wk-34",
        json!([entry(
            pid,
            "earnfm",
            "t34",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    wait_until(|| !proxy_caps::unstopped_copies(&env.store, pid).is_empty()).await;

    // Scenario B: cap lifted during /stop, then /start-checked fails with 409 containing login.
    let env2 = setup_server();
    let stop_entered = Arc::new(Notify::new());
    let allow_stop = Arc::new(Notify::new());
    let entered_c = stop_entered.clone();
    let allow_c = allow_stop.clone();
    let addr2 = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post(move || {
                    let entered_c = entered_c.clone();
                    let allow_c = allow_c.clone();
                    async move {
                        entered_c.notify_one();
                        allow_c.notified().await;
                        Json(json!({ "status": "stopped", "was_running": true }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(|| async {
                    (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "detail": "auth socks5://fixture-start-user:fixture-start-pass@198.51.100.10:1080 denied"
                        })),
                    )
                }),
            ),
    )
    .await;
    let url2 = format!("http://{addr2}");
    let pid2 = 216;
    seed_worker(&env2.store, 37, "w37", "box37", &url2, "fixture-wk-37");
    let mut def2 = capped_def("MaskStartProxy", 1.0, 90, None);
    def2["username"] = json!("fixture-start-user");
    def2["password"] = json!("fixture-start-pass");
    seed_proxy(&env2.store, pid2, def2, json!({}));
    seed_copy(&env2.store, pid2, 37, "earnfm", false, None);

    send_heartbeat(
        &env2.app,
        "w37",
        "box37",
        &url2,
        "fixture-wk-37",
        json!([entry(
            pid2,
            "earnfm",
            "t37",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(2), stop_entered.notified())
        .await
        .unwrap();
    req_json(
        &env2.app,
        &env2.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{pid2}/reset-usage"),
        None,
    )
    .await;
    forget_early_mark(&env2.store, pid2, 37, "earnfm");
    allow_stop.notify_one();
    wait_until(|| read_copy_stopped_by_cap(&env2.store, pid2, 37, "earnfm")).await;
    // Allow the eprintln! right after the DB update to flush before child exits.
    tokio::time::sleep(Duration::from_millis(50)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_heartbeats_and_resets_count_exactly() {
    let env = setup_server();
    let addr = spawn_mock(Router::new()).await;
    let url = format!("http://{addr}");
    let pid = 215;
    seed_worker(&env.store, 35, "w35", "box35", &url, "fixture-wk-35");
    seed_worker(&env.store, 36, "w36", "box36", &url, "fixture-wk-36");
    seed_proxy(
        &env.store,
        pid,
        capped_def("RaceCount", 1000.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 35, "earnfm", false, None);
    seed_copy(&env.store, pid, 36, "earnfm", false, None);

    // Phase 1: 60 concurrent rounds of two workers + concurrent proxy edits on 8 threads.
    for i in 1..=60i64 {
        let app1 = env.app.clone();
        let app2 = env.app.clone();
        let app3 = env.app.clone();
        let ck = env.owner_cookie.clone();
        let u1 = url.clone();
        let u2 = url.clone();
        let h1 = tokio::spawn(async move {
            send_heartbeat(
                &app1,
                "w35",
                "box35",
                &u1,
                "fixture-wk-35",
                json!([entry(
                    pid,
                    "earnfm",
                    "t35",
                    i * 1_000,
                    0,
                    "2026-11-01T00:00:00Z",
                    "running",
                    "running"
                )]),
            )
            .await
            .0
        });
        let h2 = tokio::spawn(async move {
            send_heartbeat(
                &app2,
                "w36",
                "box36",
                &u2,
                "fixture-wk-36",
                json!([entry(
                    pid,
                    "earnfm",
                    "t36",
                    i * 7,
                    0,
                    "2026-11-01T00:00:00Z",
                    "running",
                    "running"
                )]),
            )
            .await
            .0
        });
        let h3 = tokio::spawn(async move {
            if i % 3 == 0 {
                let _ = req_json(
                    &app3,
                    &ck,
                    Method::PATCH,
                    &format!("/api/proxies/{pid}"),
                    Some(json!({ "name": format!("RaceCount-{i}") })),
                )
                .await;
            }
        });
        assert_eq!(h1.await.unwrap(), StatusCode::OK);
        assert_eq!(h2.await.unwrap(), StatusCode::OK);
        h3.await.unwrap();
    }
    assert_eq!(read_proxy_state(&env.store, pid)["used_bytes"], 60 * 1_007);

    // Phase 2: 20 concurrent rounds of two workers + concurrent resets on 8 threads.
    for i in 61..=80i64 {
        let app1 = env.app.clone();
        let app2 = env.app.clone();
        let app3 = env.app.clone();
        let ck = env.owner_cookie.clone();
        let u1 = url.clone();
        let u2 = url.clone();
        let h1 = tokio::spawn(async move {
            send_heartbeat(
                &app1,
                "w35",
                "box35",
                &u1,
                "fixture-wk-35",
                json!([entry(
                    pid,
                    "earnfm",
                    "t35",
                    i * 1_000,
                    0,
                    "2026-11-01T00:00:00Z",
                    "running",
                    "running"
                )]),
            )
            .await
            .0
        });
        let h2 = tokio::spawn(async move {
            send_heartbeat(
                &app2,
                "w36",
                "box36",
                &u2,
                "fixture-wk-36",
                json!([entry(
                    pid,
                    "earnfm",
                    "t36",
                    i * 7,
                    0,
                    "2026-11-01T00:00:00Z",
                    "running",
                    "running"
                )]),
            )
            .await
            .0
        });
        let h3 = tokio::spawn(async move {
            req_json(
                &app3,
                &ck,
                Method::POST,
                &format!("/api/proxies/{pid}/reset-usage"),
                None,
            )
            .await
            .0
        });
        assert_eq!(h1.await.unwrap(), StatusCode::OK);
        assert_eq!(h2.await.unwrap(), StatusCode::OK);
        assert_eq!(h3.await.unwrap(), StatusCode::OK);
        let used = read_proxy_state(&env.store, pid)["used_bytes"]
            .as_i64()
            .unwrap();
        assert!(
            [0, 7, 1_000, 1_007].contains(&used),
            "unexpected used_bytes after concurrent reset: {used}"
        );
    }
}

#[tokio::test]
async fn recheck_routed_deploy_refused_when_capped_at_insert() {
    let env = setup_server();
    let deploy_calls = Arc::new(AtomicUsize::new(0));
    let dc = deploy_calls.clone();
    let addr = spawn_mock(Router::new().route(
        "/api/proxied/{slug}/{pid}/deploy-checked",
        post(move || {
            let dc = dc.clone();
            async move {
                dc.fetch_add(1, Ordering::SeqCst);
                Json(json!({ "status": "deployed", "container_id": "abc123", "exit": {} }))
            }
        }),
    ))
    .await;
    let url = format!("http://{addr}");

    let pid = 220;
    seed_worker(&env.store, 41, "w41", "box41", &url, "fixture-wk-41");
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET last_heartbeat = datetime('now'), system_info = ?1 WHERE id = 41",
            [json!({
                "os": "Linux",
                "docker_available": true,
                "containers_listed": true,
                "proxied_listed": true,
                "proxied": [],
                "features": [
                    "instances",
                    "proxy_tunnel",
                    "route_at_deploy",
                    "proxied_isolation",
                    "proxied_if_running",
                    "deploy_deadline",
                    "checked_deploy"
                ]
            })
            .to_string()],
        )
        .unwrap();
        // Force deterministic order (no sleep): cap the proxy at the exact moment
        // routed.rs inserts the proxied_copies row after its initial check_cap.
        c.execute_batch(
            "CREATE TRIGGER cap_during_insert AFTER INSERT ON proxied_copies
             BEGIN
                 UPDATE proxies
                 SET state = json_set(COALESCE(state, '{}'),
                     '$.capped_at', '2026-12-25T00:00:00+00:00',
                     '$.cap_reason', 'Capped between check and insert')
                 WHERE id = NEW.proxy_id;
             END;",
        )
        .unwrap();
    });
    seed_proxy(
        &env.store,
        pid,
        capped_def("GapProxy", 1.0, 90, None),
        json!({}),
    );

    let (status, body) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        "/api/deploy/honeygain?worker_id=41",
        Some(json!({
            "env": {
                "HONEYGAIN_EMAIL": "fixture@example.com",
                "HONEYGAIN_PASSWORD": "fixture"
            },
            "route": pid,
            "route_acknowledged": ["account_risk", "reduced_isolation"]
        })),
    )
    .await;

    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert_eq!(body["detail"], "Capped between check and insert");
    assert_eq!(
        deploy_calls.load(Ordering::SeqCst),
        0,
        "worker must not be called when cap crossed before insert committed"
    );
    let rows: i64 = env.store.with_connection(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM proxied_copies WHERE proxy_id = ?1 AND worker_id = 41 AND slug = 'honeygain'",
            [pid],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(rows, 0, "new proxied_copies row must be rolled back");
}

#[tokio::test]
async fn recheck_refused_removal_after_lift_restarts_copy() {
    let env = setup_server();
    let stop_entered = Arc::new(Notify::new());
    let allow_stop = Arc::new(Notify::new());
    let start_calls = Arc::new(AtomicUsize::new(0));

    let entered_c = stop_entered.clone();
    let allow_c = allow_stop.clone();
    let starts_c = start_calls.clone();
    let addr = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post(move || {
                    let entered_c = entered_c.clone();
                    let allow_c = allow_c.clone();
                    async move {
                        entered_c.notify_one();
                        allow_c.notified().await;
                        Json(json!({ "status": "stopped", "was_running": true }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(move || {
                    let starts_c = starts_c.clone();
                    async move {
                        starts_c.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "status": "started" }))
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}",
                delete(|| async {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({ "detail": "still removing" })),
                    )
                }),
            ),
    )
    .await;
    let url = format!("http://{addr}");

    let pid = 221;
    seed_worker(&env.store, 42, "w42", "box42", &url, "fixture-wk-42");
    seed_proxy(
        &env.store,
        pid,
        capped_def("RefusedRemProxy", 1.0, 90, None),
        json!({}),
    );
    seed_copy(
        &env.store,
        pid,
        42,
        "earnfm",
        false,
        Some("2026-12-25 00:00:00"),
    );

    // Cap crosses and stops copy while removal is pending.
    let (status, _) = send_heartbeat(
        &env.app,
        "w42",
        "box42",
        &url,
        "fixture-wk-42",
        json!([entry(
            pid,
            "earnfm",
            "t42",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(2), stop_entered.notified())
        .await
        .expect("stop should start");

    // Owner resets while /stop is in flight.
    let (rst_s, _) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{pid}/reset-usage"),
        None,
    )
    .await;
    assert_eq!(rst_s, StatusCode::OK);

    // Let /stop finish: must NOT start while removing_since is set,
    // MUST mark stopped_by_cap = 1 so a refused removal can recover.
    forget_early_mark(&env.store, pid, 42, "earnfm");
    allow_stop.notify_one();
    wait_until(|| read_copy_stopped_by_cap(&env.store, pid, 42, "earnfm")).await;
    assert_eq!(start_calls.load(Ordering::SeqCst), 0);

    // Worker refuses removal -> routed.rs clears removing_since.
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE proxied_copies SET removing_since = NULL WHERE proxy_id = ?1 AND worker_id = 42 AND slug = 'earnfm'",
            [pid],
        )
        .unwrap();
    });

    // Next heartbeat reports copy down -> cap-release retry starts it!
    let (s2, _) = send_heartbeat(
        &env.app,
        "w42",
        "box42",
        &url,
        "fixture-wk-42",
        json!([entry(
            pid,
            "earnfm",
            "t42",
            0,
            0,
            "2026-11-01T00:00:00Z",
            "exited",
            "exited"
        )]),
    )
    .await;
    assert_eq!(s2, StatusCode::OK);
    wait_until(|| start_calls.load(Ordering::SeqCst) == 1).await;
    wait_until(|| !read_copy_stopped_by_cap(&env.store, pid, 42, "earnfm")).await;
}

/// A stop whose answer is lost, or that fails halfway, may have stopped the copy: it stays the
/// limit's, and a reset starts it again. A stop that was refused or never sent changes nothing.
#[tokio::test]
async fn cap_stop_without_an_answer_keeps_the_copy_for_the_next_reset() {
    let lost = || axum::response::IntoResponse::into_response((StatusCode::OK, "{\"status\":"));
    let failed = || {
        axum::response::IntoResponse::into_response((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": "worker boom" })),
        ))
    };
    let refused = || {
        axum::response::IntoResponse::into_response((
            StatusCode::CONFLICT,
            Json(json!({ "detail": "not now" })),
        ))
    };
    type Answer = fn() -> axum::response::Response;
    for (pid, answer, kept) in [
        (240i64, Some(lost as Answer), true),
        (241, Some(failed as Answer), true),
        (242, Some(refused as Answer), false),
        (243, None, false), // nobody listens
    ] {
        let env = setup_server();
        let starts = Arc::new(AtomicUsize::new(0));
        let starts_c = starts.clone();
        let url = match answer {
            Some(answer) => {
                let addr = spawn_mock(
                    Router::new()
                        .route(
                            "/api/proxied/{slug}/{pid}/stop",
                            post(move || async move { answer() }),
                        )
                        .route(
                            "/api/proxied/{slug}/{pid}/start-checked",
                            post(move || {
                                let starts_c = starts_c.clone();
                                async move {
                                    starts_c.fetch_add(1, Ordering::SeqCst);
                                    Json(json!({ "status": "started" }))
                                }
                            }),
                        ),
                )
                .await;
                format!("http://{addr}")
            }
            None => {
                let addr = spawn_mock(Router::new()).await;
                let free = tokio::net::TcpListener::bind((addr.ip(), 0)).await.unwrap();
                format!("http://{}", free.local_addr().unwrap())
            }
        };
        seed_worker(&env.store, 40, "w40", "box40", &url, "fixture-wk-40");
        seed_proxy(
            &env.store,
            pid,
            capped_def("Lost", 1.0, 90, None),
            json!({}),
        );
        seed_copy(&env.store, pid, 40, "earnfm", false, None);
        for (bytes, status) in [(950_000_000, "running"), (950_000_001, "exited")] {
            let (code, _) = send_heartbeat(
                &env.app,
                "w40",
                "box40",
                &url,
                "fixture-wk-40",
                json!([entry(
                    pid,
                    "earnfm",
                    "t40",
                    bytes,
                    0,
                    "2026-11-01T00:00:00Z",
                    status,
                    status
                )]),
            )
            .await;
            assert_eq!(code, StatusCode::OK);
            // Only the first report starts a stop; its round must be over before the reset.
            wait_for_cap_round(&env.store, pid).await;
            assert!(!proxy_caps::unstopped_copies(&env.store, pid).is_empty());
        }
        assert_eq!(
            read_copy_stopped_by_cap(&env.store, pid, 40, "earnfm"),
            kept,
            "proxy {pid}"
        );
        let (code, reset) = req_json(
            &env.app,
            &env.owner_cookie,
            Method::POST,
            &format!("/api/proxies/{pid}/reset-usage"),
            None,
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        let expected = if kept {
            json!(["earnfm on worker 40"])
        } else {
            json!([])
        };
        assert_eq!(reset["started"], expected, "proxy {pid}");
        assert_eq!(starts.load(Ordering::SeqCst), usize::from(kept));
        assert!(!read_copy_stopped_by_cap(&env.store, pid, 40, "earnfm"));
    }
}

/// The limit is lifted while a stop runs, and the answer to that stop is lost: the reset left
/// the copy to the stop, so the stop starts it again. The same holds for a second stop of a
/// copy that an earlier stop took down.
#[tokio::test]
async fn cap_lifted_during_a_stop_without_an_answer_starts_the_copy_again() {
    lift_during_a_stop(false, "{\"status\":").await;
    lift_during_a_stop(true, r#"{"status": "stopped", "was_running": false}"#).await;
}

async fn lift_during_a_stop(marked: bool, answer: &'static str) {
    let env = setup_server();
    let (entered, finish) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let starts = Arc::new(AtomicUsize::new(0));
    let (entered_c, finish_c, starts_c) = (entered.clone(), finish.clone(), starts.clone());
    let addr = spawn_mock(
        Router::new()
            .route(
                "/api/proxied/{slug}/{pid}/stop",
                post(move || {
                    let (entered_c, finish_c) = (entered_c.clone(), finish_c.clone());
                    async move {
                        entered_c.notify_one();
                        finish_c.notified().await;
                        ([(header::CONTENT_TYPE, "application/json")], answer)
                    }
                }),
            )
            .route(
                "/api/proxied/{slug}/{pid}/start-checked",
                post(move || {
                    let starts_c = starts_c.clone();
                    async move {
                        starts_c.fetch_add(1, Ordering::SeqCst);
                        Json(json!({ "status": "started" }))
                    }
                }),
            ),
    )
    .await;
    let url = format!("http://{addr}");
    let pid = 244;
    seed_worker(&env.store, 41, "w41", "box41", &url, "fixture-wk-41");
    seed_proxy(
        &env.store,
        pid,
        capped_def("Lost", 1.0, 90, None),
        json!({}),
    );
    seed_copy(&env.store, pid, 41, "earnfm", marked, None);
    send_heartbeat(
        &env.app,
        "w41",
        "box41",
        &url,
        "fixture-wk-41",
        json!([entry(
            pid,
            "earnfm",
            "t41",
            950_000_000,
            0,
            "2026-11-01T00:00:00Z",
            "running",
            "running"
        )]),
    )
    .await;
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("the stop reaches the worker");
    let (code, reset) = tokio::time::timeout(
        Duration::from_secs(10),
        req_json(
            &env.app,
            &env.owner_cookie,
            Method::POST,
            &format!("/api/proxies/{pid}/reset-usage"),
            None,
        ),
    )
    .await
    .expect("a reset does not wait for a running stop");
    assert_eq!((code, &reset["started"]), (StatusCode::OK, &json!([])));
    finish.notify_one();
    wait_until(|| {
        starts.load(Ordering::SeqCst) == 1
            && !read_copy_stopped_by_cap(&env.store, pid, 41, "earnfm")
    })
    .await;
    wait_until(|| proxy_caps::unstopped_copies(&env.store, pid).is_empty()).await;
}
