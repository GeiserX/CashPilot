mod common;

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    routing::post,
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tower::ServiceExt;

const TYPED_BY_OWNER: &str = "FixturePass123!";
const BUNDLE_WORDS: &str = "fixture-passphrase";
const NEW_LOGIN: &str = "fixture-updated";
const READONLY_KEY: &str = "fixture-ro-key";
const ADMIN_KEY: &str = "fixture-adm-key";
const FLEET_KEY: &str = "fixture-flt-key";
const METRICS_KEY: &str = "fixture-met-key";

/// The proxy variables of the process, cleared for one test and put back when it ends.
struct SavedProxyEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl SavedProxyEnv {
    fn clear() -> Self {
        let saved = [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
            "REQUEST_METHOD",
        ]
        .map(|name| (name, std::env::var_os(name)))
        .to_vec();
        for (name, _) in &saved {
            // SAFETY: only one test of this binary changes these variables.
            #[allow(unsafe_code)]
            unsafe {
                std::env::remove_var(name);
            }
        }
        Self(saved)
    }
}

impl Drop for SavedProxyEnv {
    fn drop(&mut self) {
        for (name, value) in &self.0 {
            // SAFETY: as in `clear`.
            #[allow(unsafe_code)]
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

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
        .unwrap_or_else(|_| json!({"raw": String::from_utf8_lossy(&bytes)}));
    (status, val)
}

async fn spawn_mock_worker(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind((common::local_ip(), 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

fn seed_worker_and_proxy(store: &ServerStore, worker_url: &str, wid: i64, pid: i64) -> (i64, i64) {
    let def_enc = store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Home Proxy",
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
                "cap_gb": null,
                "cap_threshold_pct": 90,
                "reset_day": null
            })
            .to_string(),
        )
        .unwrap();
    let spec_enc = store
        .fernet()
        .encrypt_value(
            &json!({
                "image": "honeygain/honeygain",
                "env": {"HONEYGAIN_EMAIL": "fixture@example.com"},
                "instances": 1
            })
            .to_string(),
        )
        .unwrap();
    let key_enc = store.fernet().encrypt_value("fixture-worker-key").unwrap();
    store
        .with_connection(|c| -> rusqlite::Result<(i64, i64)> {
            c.execute(
                "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, system_info, api_key_enc, key_confirmed)
                 VALUES (?1, 'box-1', ?2, 'cid-box-1', 'online', datetime('now'), ?3, ?4, 1)",
                rusqlite::params![
                    wid,
                    worker_url,
                    json!({
                        "docker_available": true,
                        "containers_listed": true,
                        "proxied_listed": true,
                        "features": ["proxy_tunnel", "proxied_isolation", "proxied_if_running"],
                        "proxied": []
                    })
                    .to_string(),
                    key_enc,
                ],
            )?;
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (?1, ?2, '{}')",
                rusqlite::params![pid, def_enc],
            )?;
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('honeygain', ?1, ?2)",
                rusqlite::params![wid, spec_enc],
            )?;
            Ok((wid, pid))
        })
        .unwrap()
}

#[tokio::test]
async fn proxy_lock_released_during_copy_add_and_page_commands() {
    let env = setup_server();
    let deploy_entered = Arc::new(Notify::new());
    let deploy_release = Arc::new(Notify::new());
    let start_entered = Arc::new(Notify::new());
    let start_release = Arc::new(Notify::new());

    let de = deploy_entered.clone();
    let dr = deploy_release.clone();
    let se = start_entered.clone();
    let sr = start_release.clone();
    let worker_router = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
        let de = de.clone();
        let dr = dr.clone();
        let se = se.clone();
        let sr = sr.clone();
        async move {
            let p = uri.path();
            if m == Method::GET {
                return Json(if p == "/api/status" {
                    json!({"proxied_only": false})
                } else {
                    json!({"expected_container": "none"})
                });
            }
            if p.contains("/deploy") {
                de.notify_one();
                dr.notified().await;
                Json(json!({"status": "ok", "container_id": "a".repeat(64), "containers": ["earner"]}))
            } else if p.contains("/start") {
                se.notify_one();
                sr.notified().await;
                Json(json!({"status": "started"}))
            } else {
                Json(json!({"status": "ok"}))
            }
        }
    });
    let addr = spawn_mock_worker(worker_router).await;
    let (wid, pid) = seed_worker_and_proxy(&env.store, &format!("http://{addr}"), 101, 101);

    // 1. Copy add holds worker HTTP call open; PATCH /api/proxies/{pid} must NOT block.
    let app_add = env.app.clone();
    let cookie_add = env.owner_cookie.clone();
    let add_task = tokio::spawn(async move {
        req_json(
            &app_add,
            &cookie_add,
            Method::POST,
            &format!("/api/proxies/{pid}/copies"),
            Some(json!({
                "worker_id": wid,
                "slug": "honeygain",
                "acknowledged": ["account_risk", "reduced_isolation"]
            })),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(5), deploy_entered.notified())
        .await
        .expect("worker deploy-checked should be reached");

    let (patch_status, patch_body) = tokio::time::timeout(
        Duration::from_secs(2),
        req_json(
            &env.app,
            &env.owner_cookie,
            Method::PATCH,
            &format!("/api/proxies/{pid}"),
            Some(json!({"name": "Renamed During Add"})),
        ),
    )
    .await
    .expect("PATCH /api/proxies/{pid} must not stall while copy add waits on worker");
    assert_eq!(patch_status, StatusCode::OK, "patch body: {patch_body}");
    assert_eq!(patch_body["name"], "Renamed During Add");

    deploy_release.notify_one();
    let (add_status, add_body) = add_task.await.unwrap();
    assert_eq!(add_status, StatusCode::OK, "add body: {add_body}");

    // 2. Page Start command holds worker HTTP call open; PATCH /api/proxies/{pid} must NOT block.
    let app_start = env.app.clone();
    let cookie_start = env.owner_cookie.clone();
    let start_task = tokio::spawn(async move {
        req_json(
            &app_start,
            &cookie_start,
            Method::POST,
            &format!("/api/proxies/{pid}/copies/{wid}/honeygain/start"),
            Some(json!({})),
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(5), start_entered.notified())
        .await
        .expect("worker start-checked should be reached");

    let (patch2_status, patch2_body) = tokio::time::timeout(
        Duration::from_secs(2),
        req_json(
            &env.app,
            &env.owner_cookie,
            Method::PATCH,
            &format!("/api/proxies/{pid}"),
            Some(json!({"name": "Renamed During Start"})),
        ),
    )
    .await
    .expect("PATCH /api/proxies/{pid} must not stall while page start waits on worker");
    assert_eq!(patch2_status, StatusCode::OK, "patch2 body: {patch2_body}");
    assert_eq!(patch2_body["name"], "Renamed During Start");

    start_release.notify_one();
    let (start_status, start_body) = start_task.await.unwrap();
    assert_eq!(start_status, StatusCode::OK, "start body: {start_body}");
}

#[tokio::test]
async fn delete_proxy_races_safely_with_copy_add_no_orphaned_copy() {
    let env = setup_server();
    let calls = Arc::new(Mutex::new(0usize));
    let calls_c = calls.clone();
    let worker_router = Router::new().route(
        "/api/proxied/{slug}/{pid}/deploy-checked",
        post(move || {
            let calls_c = calls_c.clone();
            async move {
                *calls_c.lock().unwrap() += 1;
                Json(json!({"status": "deployed", "container_id": "b".repeat(64)}))
            }
        }),
    );
    let addr = spawn_mock_worker(worker_router).await;
    let (wid, pid) = seed_worker_and_proxy(&env.store, &format!("http://{addr}"), 102, 102);

    let app1 = env.app.clone();
    let c1 = env.owner_cookie.clone();
    let app2 = env.app.clone();
    let c2 = env.owner_cookie.clone();

    let del_uri = format!("/api/proxies/{pid}");
    let add_uri = format!("/api/proxies/{pid}/copies");
    let (del_res, add_res) = tokio::join!(
        req_json(&app1, &c1, Method::DELETE, &del_uri, None),
        req_json(
            &app2,
            &c2,
            Method::POST,
            &add_uri,
            Some(json!({
                "worker_id": wid,
                "slug": "honeygain",
                "acknowledged": ["account_risk", "reduced_isolation"]
            })),
        )
    );

    let (proxy_exists, copy_count): (bool, i64) = env
        .store
        .with_connection(|c| {
            let pe: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM proxies WHERE id = ?1)",
                [pid],
                |r| r.get(0),
            )?;
            let cc: i64 = c.query_row(
                "SELECT COUNT(*) FROM proxied_copies WHERE proxy_id = ?1",
                [pid],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((pe, cc))
        })
        .unwrap();

    if del_res.0 == StatusCode::OK {
        assert_eq!(add_res.0, StatusCode::NOT_FOUND, "add_res={add_res:?}");
        assert!(!proxy_exists);
        assert_eq!(
            copy_count, 0,
            "deleted proxy must never leave an orphaned copy row"
        );
    } else {
        assert_eq!(del_res.0, StatusCode::CONFLICT, "del_res={del_res:?}");
        assert_eq!(add_res.0, StatusCode::OK, "add_res={add_res:?}");
        assert!(proxy_exists);
        assert_eq!(copy_count, 1);
    }
}

#[tokio::test]
async fn heartbeat_retries_failed_proxy_cap_releases_excluding_removing() {
    let env = setup_server();
    let started_slugs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let notify = Arc::new(Notify::new());
    let slugs_c = started_slugs.clone();
    let notify_c = notify.clone();
    let worker_router = Router::new().route(
        "/api/proxied/{slug}/{pid}/start-checked",
        post(
            move |axum::extract::Path((slug, _pid)): axum::extract::Path<(String, i64)>,
                  Json(body): Json<Value>| {
                let slugs_c = slugs_c.clone();
                let notify_c = notify_c.clone();
                async move {
                    assert_eq!(body["unless_tripped"], json!(true));
                    slugs_c.lock().unwrap().push(slug);
                    notify_c.notify_one();
                    Json(json!({"status": "started"}))
                }
            },
        ),
    );
    let addr = spawn_mock_worker(worker_router).await;
    let (wid, pid) = seed_worker_and_proxy(&env.store, &format!("http://{addr}"), 103, 103);

    // Insert two copies with stopped_by_cap = 1:
    // - honeygain (removing_since IS NULL): must be retried on heartbeat.
    // - earnapp (removing_since set): must NOT be retried.
    // - pawns (reported running): this report can be older than the stop, so its mark stays.
    env.store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, removing_since, acknowledged)
                 VALUES (?1, ?2, 'honeygain', 1, NULL, '[]')",
                rusqlite::params![pid, wid],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, removing_since, acknowledged)
                 VALUES (?1, ?2, 'earnapp', 1, datetime('now'), '[]')",
                rusqlite::params![pid, wid],
            )?;
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, acknowledged)
                 VALUES (?1, ?2, 'pawns', 1, '[]')",
                rusqlite::params![pid, wid],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    // Send a real worker heartbeat reporting both copies stopped. The tunnel of honeygain
    // still runs, because another copy shares it: that must not hold the retry back.
    let hb = json!({
        "name": "box-1",
        "client_id": "cid-box-1",
        "url": format!("http://{addr}"),
        "containers": [],
        "apps": [],
        "system_info": {
            "docker_available": true,
            "containers_listed": true,
            "proxied_listed": true,
            "features": ["proxy_tunnel", "proxied_isolation", "proxied_if_running"],
            "proxied": [
                {"proxy_id": pid, "slug": "honeygain", "status": "exited", "tunnel_status": "running"},
                {"proxy_id": pid, "slug": "earnapp", "status": "exited", "tunnel_status": "exited"},
                {"proxy_id": pid, "slug": "pawns", "status": "running", "tunnel_status": "running"}
            ]
        }
    });
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, "Bearer fixture-worker-key")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    tokio::time::timeout(Duration::from_secs(5), notify.notified())
        .await
        .expect("heartbeat must retry stopped_by_cap copy on uncapped proxy");

    // Allow the background task to clear stopped_by_cap in SQLite.
    for _ in 0..40 {
        let hg_capped: i64 = env
            .store
            .with_connection(|c| {
                c.query_row(
                    "SELECT stopped_by_cap FROM proxied_copies WHERE proxy_id=?1 AND worker_id=?2 AND slug='honeygain'",
                    rusqlite::params![pid, wid],
                    |r| r.get(0),
                )
            })
            .unwrap();
        if hg_capped == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(*started_slugs.lock().unwrap(), vec!["honeygain".to_owned()]);
    let (hg_capped, ea_capped): (i64, i64) = env
        .store
        .with_connection(|c| {
            let hg = c.query_row(
                "SELECT stopped_by_cap FROM proxied_copies WHERE proxy_id=?1 AND worker_id=?2 AND slug='honeygain'",
                rusqlite::params![pid, wid],
                |r| r.get(0),
            )?;
            let ea = c.query_row(
                "SELECT stopped_by_cap FROM proxied_copies WHERE proxy_id=?1 AND worker_id=?2 AND slug='earnapp'",
                rusqlite::params![pid, wid],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((hg, ea))
        })
        .unwrap();
    assert_eq!(hg_capped, 0, "retried copy must clear stopped_by_cap");
    assert_eq!(ea_capped, 1, "removing copy must never be retried");
    let pawns_capped: i64 = env
        .store
        .with_connection(|c| {
            c.query_row(
                "SELECT stopped_by_cap FROM proxied_copies WHERE proxy_id=?1 AND worker_id=?2 AND slug='pawns'",
                rusqlite::params![pid, wid],
                |r| r.get(0),
            )
        })
        .unwrap();
    assert_eq!(
        pawns_capped, 1,
        "a report made before the stop must not clear the mark"
    );
}

#[tokio::test]
async fn pending_restore_survives_503_and_empty_heartbeat_blocking_second_box_with_409() {
    let env = setup_server();

    // Box A returns 503 on /api/containers/{slug}/restore (outcome unknown: worker may still finish restoring).
    let worker_a_router = Router::new().route(
        "/api/containers/{slug}/restore",
        post(|| async {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": "busy"})),
            )
        }),
    );
    let addr_a = spawn_mock_worker(worker_a_router).await;

    // Box B counts any /api/containers/{slug}/restore calls; it must receive 0.
    let box_b_calls = Arc::new(Mutex::new(0usize));
    let box_b_calls_c = box_b_calls.clone();
    let worker_b_router = Router::new().route(
        "/api/containers/{slug}/restore",
        post(move || {
            let box_b_calls_c = box_b_calls_c.clone();
            async move {
                *box_b_calls_c.lock().unwrap() += 1;
                Json(json!({"status": "restored", "files": 1, "started": true}))
            }
        }),
    );
    let addr_b = spawn_mock_worker(worker_b_router).await;

    let key_a_enc = env
        .store
        .fernet()
        .encrypt_value("fixture-key-box-a")
        .unwrap();
    let key_b_enc = env
        .store
        .fernet()
        .encrypt_value("fixture-key-box-b")
        .unwrap();
    let si = json!({
        "docker_available": true,
        "containers_listed": true,
        "features": ["instances", "state_backup", "state_restore", "isolation_default", "fence_gated"]
    })
    .to_string();
    let (wid_a, wid_b) = (105i64, 106i64);
    env.store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, system_info, api_key_enc, key_confirmed)
                 VALUES (?1, 'box-a', ?2, 'cid-box-a', 'online', datetime('now'), ?3, ?4, 1)",
                rusqlite::params![wid_a, format!("http://{addr_a}"), &si, &key_a_enc],
            )?;
            c.execute(
                "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, system_info, api_key_enc, key_confirmed)
                 VALUES (?1, 'box-b', ?2, 'cid-box-b', 'online', datetime('now'), ?3, ?4, 1)",
                rusqlite::params![wid_b, format!("http://{addr_b}"), &si, &key_b_enc],
            )?;
            Ok(())
        })
        .unwrap();

    let mut meta = serde_json::Map::new();
    meta.insert("slug".into(), Value::String("mysterium".into()));
    meta.insert("worker".into(), Value::String("origin-box".into()));
    meta.insert("targets".into(), json!(["/var/lib/mysterium-node"]));
    let bundle = cashpilot_backup::seal(
        b"fixture-restore-payload",
        cashpilot_backup::SealTarget::Passphrase(BUNDLE_WORDS),
        meta,
    )
    .unwrap();

    let upload_bundle = |bytes: Vec<u8>| {
        let app = env.app.clone();
        let cookie = env.owner_cookie.clone();
        async move {
            let resp = app
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/api/restore/upload")
                        .header(header::HOST, "localhost")
                        .header(header::ORIGIN, "http://localhost")
                        .header(header::COOKIE, cookie)
                        .header(header::CONTENT_TYPE, "application/octet-stream")
                        .body(Body::from(bytes))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body: Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            body["upload_id"].as_str().unwrap().to_owned()
        }
    };

    // 1. Restore to box A fails with 503, leaving a young `pending` backup row.
    let upload_a = upload_bundle(bundle.clone()).await;
    let (status_a, body_a) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        "/api/restore",
        Some(json!({
            "upload_id": upload_a,
            "worker_id": wid_a,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": BUNDLE_WORDS,
            "step_up_password": TYPED_BY_OWNER,
            "mode": "move"
        })),
    )
    .await;
    assert_eq!(
        status_a,
        StatusCode::SERVICE_UNAVAILABLE,
        "box A restore must surface 503: {body_a}"
    );

    // 2. A full heartbeat from box A arrives with no container yet: young `pending` row must survive.
    let hb_a = json!({
        "name": "box-a",
        "client_id": "cid-box-a",
        "url": format!("http://{addr_a}"),
        "containers": [],
        "apps": [],
        "system_info": {
            "docker_available": true,
            "containers_listed": true,
            "features": ["instances", "state_backup", "state_restore", "isolation_default", "fence_gated"]
        }
    });
    let hb_resp = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, "Bearer fixture-key-box-a")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb_a.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hb_resp.status(), StatusCode::OK);

    let pending_source: Option<String> = env
        .store
        .with_connection(|c| {
            use rusqlite::OptionalExtension as _;
            c.query_row(
                "SELECT source FROM device_identities WHERE worker_id = ?1 AND slug = 'mysterium' AND kind = 'backup'",
                [wid_a],
                |r| r.get(0),
            )
            .optional()
        })
        .unwrap();
    assert_eq!(
        pending_source.as_deref(),
        Some("pending"),
        "young pending row must not be deleted by a missing-container heartbeat"
    );

    // 3. Restoring the same identity onto box B must still be rejected with 409 and 0 calls to box B.
    let upload_b = upload_bundle(bundle).await;
    let (status_b, body_b) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        "/api/restore",
        Some(json!({
            "upload_id": upload_b,
            "worker_id": wid_b,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": BUNDLE_WORDS,
            "step_up_password": TYPED_BY_OWNER,
            "mode": "move"
        })),
    )
    .await;
    assert_eq!(
        status_b,
        StatusCode::CONFLICT,
        "second box restore must get 409 while young pending row exists on box A: {body_b}"
    );
    assert_eq!(
        *box_b_calls.lock().unwrap(),
        0,
        "box B must never receive /api/restore when blocked by pending row on box A"
    );
}

#[tokio::test]
async fn copy_add_releases_proxy_lock_before_deploy_lock_and_rereads_proxy_under_copy_lock() {
    let env = setup_server();
    let seen_passwords: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let pw_c = seen_passwords.clone();
    let worker_router = Router::new().fallback(
        move |m: Method, uri: axum::http::Uri, body: axum::body::Bytes| {
            let pw_c = pw_c.clone();
            async move {
                let p = uri.path();
                if m == Method::GET {
                    return Json(if p == "/api/status" {
                        json!({"proxied_only": false})
                    } else {
                        json!({"expected_container": "none"})
                    });
                }
                if p.contains("/deploy")
                    && let Ok(v) = serde_json::from_slice::<Value>(&body)
                    && let Some(pw) = v["proxy"]["password"].as_str()
                {
                    pw_c.lock().unwrap().push(pw.to_owned());
                }
                Json(json!({"status": "ok", "container_id": "c".repeat(64), "containers": ["earner"]}))
            }
        },
    );
    let addr = spawn_mock_worker(worker_router).await;
    let (wid, pid) = seed_worker_and_proxy(&env.store, &format!("http://{addr}"), 107, 107);

    // Hold the deploy lock for (honeygain, wid) to simulate another operation in flight.
    let deploy_guard =
        cashpilot_server::deployment_forget::acquire_deploy_lock_waiting("honeygain", Some(wid))
            .await
            .unwrap();

    let app_add = env.app.clone();
    let cookie_add = env.owner_cookie.clone();
    let add_task = tokio::spawn(async move {
        req_json(
            &app_add,
            &cookie_add,
            Method::POST,
            &format!("/api/proxies/{pid}/copies"),
            Some(json!({
                "worker_id": wid,
                "slug": "honeygain",
                "acknowledged": ["account_risk", "reduced_isolation"]
            })),
        )
        .await
    });

    // Wait until copy add has reserved the proxied_copies row under the proxy lock and moved on
    // to wait on the deploy lock.
    let mut reserved = false;
    for _ in 0..80 {
        let exists: bool = env
            .store
            .with_connection(|c| {
                c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM proxied_copies WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = 'honeygain')",
                    rusqlite::params![pid, wid],
                    |r| r.get(0),
                )
            })
            .unwrap();
        if exists {
            reserved = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        reserved,
        "copy add should reserve proxied_copies before waiting on deploy lock"
    );

    // While deploy_lock is STILL held, PATCH /api/proxies/{pid} must answer immediately (proxy lock
    // was released right after reservation) and update the proxy password.
    let (patch_status, patch_body) = tokio::time::timeout(
        Duration::from_secs(2),
        req_json(
            &env.app,
            &env.owner_cookie,
            Method::PATCH,
            &format!("/api/proxies/{pid}"),
            Some(json!({
                "name": "Updated While Deploy Locked",
                "password": NEW_LOGIN
            })),
        ),
    )
    .await
    .expect("PATCH /api/proxies/{pid} must not block while copy add waits on deploy lock");
    assert_eq!(patch_status, StatusCode::OK, "patch body: {patch_body}");

    // Release deploy lock so copy add proceeds; it must re-read the proxy under copy_lock and send
    // the updated password to the worker.
    drop(deploy_guard);
    let (add_status, add_body) = tokio::time::timeout(Duration::from_secs(5), add_task)
        .await
        .expect("copy add must finish after deploy lock is released")
        .unwrap();
    assert_eq!(add_status, StatusCode::OK, "add body: {add_body}");
    assert_eq!(
        *seen_passwords.lock().unwrap(),
        vec![NEW_LOGIN.to_owned()],
        "copy add must re-read the proxy definition under copy_lock before calling the worker"
    );
}

#[tokio::test]
async fn heartbeat_cap_retry_skips_running_copy_and_capped_proxy() {
    let env = setup_server();
    let started: Arc<Mutex<Vec<(i64, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let notify = Arc::new(Notify::new());
    let started_c = started.clone();
    let notify_c = notify.clone();
    let worker_router = Router::new().route(
        "/api/proxied/{slug}/{pid}/start-checked",
        post(
            move |axum::extract::Path((slug, pid)): axum::extract::Path<(String, i64)>| {
                let started_c = started_c.clone();
                let notify_c = notify_c.clone();
                async move {
                    started_c.lock().unwrap().push((pid, slug));
                    notify_c.notify_one();
                    Json(json!({"status": "started"}))
                }
            },
        ),
    );
    let addr = spawn_mock_worker(worker_router).await;
    let (wid, pid_open) = seed_worker_and_proxy(&env.store, &format!("http://{addr}"), 108, 108);
    let pid_capped = 109i64;
    let def_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({
                "name": "Capped Proxy",
                "kind": "socks5",
                "host": "198.51.100.11",
                "port": 1080,
                "username": "",
                "password": "",
                "auth_key": "",
                "wg_config": "",
                "exit_node": "",
                "login_server": "",
                "rotating": false,
                "cap_gb": 10,
                "cap_threshold_pct": 90,
                "reset_day": 1
            })
            .to_string(),
        )
        .unwrap();
    env.store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO proxies (id, definition_encrypted, state) VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    pid_capped,
                    def_enc,
                    json!({"capped_at": "2026-12-25T00:00:00Z"}).to_string()
                ],
            )?;
            // 1. Running copy on uncapped proxy -> must be skipped.
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, removing_since, acknowledged)
                 VALUES (?1, ?2, 'honeygain', 1, NULL, '[]')",
                rusqlite::params![pid_open, wid],
            )?;
            // 2. Exited copy on capped proxy -> must be skipped.
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, removing_since, acknowledged)
                 VALUES (?1, ?2, 'earnapp', 1, NULL, '[]')",
                rusqlite::params![pid_capped, wid],
            )?;
            // 3. Sentinel exited copy on uncapped proxy -> must be retried.
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, removing_since, acknowledged)
                 VALUES (?1, ?2, 'traffmonetizer', 1, NULL, '[]')",
                rusqlite::params![pid_open, wid],
            )?;
            Ok(())
        })
        .unwrap();

    let hb = json!({
        "name": "box-1",
        "client_id": "cid-box-1",
        "url": format!("http://{addr}"),
        "containers": [],
        "apps": [],
        "system_info": {
            "docker_available": true,
            "containers_listed": true,
            "proxied_listed": true,
            "features": ["proxy_tunnel", "proxied_isolation", "proxied_if_running"],
            "proxied": [
                {"proxy_id": pid_open, "slug": "honeygain", "status": "running", "tunnel_status": "running"},
                {"proxy_id": pid_capped, "slug": "earnapp", "status": "exited", "tunnel_status": "exited"},
                {"proxy_id": pid_open, "slug": "traffmonetizer", "status": "exited", "tunnel_status": "exited"}
            ]
        }
    });
    let resp = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, "Bearer fixture-worker-key")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    tokio::time::timeout(Duration::from_secs(5), notify.notified())
        .await
        .expect("sentinel uncapped exited copy must be retried");

    for _ in 0..40 {
        let tm_capped: i64 = env
            .store
            .with_connection(|c| {
                c.query_row(
                    "SELECT stopped_by_cap FROM proxied_copies WHERE proxy_id=?1 AND worker_id=?2 AND slug='traffmonetizer'",
                    rusqlite::params![pid_open, wid],
                    |r| r.get(0),
                )
            })
            .unwrap();
        if tm_capped == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        *started.lock().unwrap(),
        vec![(pid_open, "traffmonetizer".to_owned())],
        "cap retry must skip running copies and capped proxies"
    );
}

#[tokio::test]
async fn owner_page_updates_background_locale_persists_and_rolls_back_on_db_error() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password(TYPED_BY_OWNER).unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![&hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('viewer', ?1, 'viewer')",
            rusqlite::params![&hash],
        )
        .unwrap();
    });

    let health = Arc::new(Mutex::new(cashpilot_server_jobs::RuntimeHealth {
        background_locale: "en".to_owned(),
        ..Default::default()
    }));
    let routers = cashpilot_server::router::build_routers_with_jobs_health(
        ServerRouterConfig {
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
        },
        true,
        None,
        None,
        Some(health.clone()),
    )
    .unwrap();

    let owner_tok = routers.auth.sessions.create_token(1, "owner", Role::Owner);
    let viewer_tok = routers
        .auth
        .sessions
        .create_token(2, "viewer", Role::Viewer);

    // 1. Viewer opening `/` with cp-lang=fr must NOT change background locale.
    let resp = routers
        .ui
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .header(
                    header::COOKIE,
                    format!("cashpilot_session={viewer_tok}; cp-lang=fr"),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(health.lock().unwrap().background_locale, "en");
    assert_eq!(store.get_background_locale().unwrap(), None);

    // 2. Owner opening `/` with cp-lang=es updates in-memory and persists `_background_locale`.
    let resp = routers
        .ui
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .header(
                    header::COOKIE,
                    format!("cashpilot_session={owner_tok}; cp-lang=es"),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(health.lock().unwrap().background_locale, "es");
    assert_eq!(
        store.get_background_locale().unwrap().as_deref(),
        Some("es")
    );

    // 3. On DB write failure, page still returns 200 and in-memory locale rolls back to "es".
    store
        .with_connection(|c| {
            c.execute_batch(
                "CREATE TRIGGER fail_bg_locale BEFORE INSERT ON config
                 WHEN NEW.key = '_background_locale'
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;
                 CREATE TRIGGER fail_bg_locale_upd BEFORE UPDATE ON config
                 WHEN NEW.key = '_background_locale'
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
        })
        .unwrap();
    let resp = routers
        .ui
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .header(
                    header::COOKIE,
                    format!("cashpilot_session={owner_tok}; cp-lang=de"),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        health.lock().unwrap().background_locale,
        "es",
        "failed DB write must roll back in-memory background locale"
    );
}

#[tokio::test]
async fn reward_auto_consent_writes_ten_columns_and_wait_propagates_db_error() {
    let env = setup_server();
    // Seed mysterium credentials + deployment + claim_state with stale failures/paused and a hold_until.
    env.store
        .set_config("mysterium_email", "fixture@example.com")
        .unwrap();
    env.store
        .set_config("mysterium_password", "fixture")
        .unwrap();
    env.store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployments (slug, container_id, status) VALUES ('mysterium', 'cid-myst-1', 'running')",
                [],
            )?;
            c.execute(
                "INSERT INTO claim_state (slug, auto_enabled, paused, failures, posts, posts_window, hold_until, notify_pending)
                 VALUES ('mysterium', 0, 'captcha', 3, 2, '2026-12-24', '2026-12-26T00:00:00+00:00', 'paused')",
                [],
            )?;
            Ok::<_, rusqlite::Error>(())
        })
        .unwrap();

    // Turning auto-claim ON writes all 10 consent columns cleanly while preserving hold_until.
    let (status, body) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::PUT,
        "/api/claims/mysterium/auto",
        Some(json!({"enabled": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "auto on body: {body}");

    type ClaimRow = (
        i64,
        Option<String>,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: ClaimRow = env
        .store
        .with_connection(|c| {
            c.query_row(
                "SELECT auto_enabled, paused, failures, posts, next_attempt_at, hold_until, notify_pending
                 FROM claim_state WHERE slug = 'mysterium'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
        })
        .unwrap();
    assert_eq!(row.0, 1, "auto_enabled must be 1");
    assert_eq!(row.1, None, "paused must be cleared on fresh yes");
    assert_eq!(row.2, 0, "failures must be reset to 0");
    assert_eq!(row.3, 0, "posts must be reset to 0");
    assert!(row.4.is_some(), "next_attempt_at must be persisted");
    assert_eq!(
        row.5.as_deref(),
        Some("2026-12-26T00:00:00+00:00"),
        "unchanged hold_until must be preserved"
    );
    assert_eq!(row.6, None, "notify_pending must be cleared");

    // Dropping claim_state simulates a SQLite read error on auto-off (LockMode::Wait):
    // must return 500 instead of treating it as auto-claim being off.
    env.store
        .with_connection(|c| c.execute("DROP TABLE claim_state", []))
        .unwrap();
    let (status, _body) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::PUT,
        "/api/claims/mysterium/auto",
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "DB read error on auto-off must not be treated as auto-claim being off"
    );
}

#[tokio::test]
async fn server_outbound_clients_proxy_rules_fail_closed_socks_dns_and_special_chars() {
    use cashpilot_collectors_live::proxy::ProxyEnv;
    use cashpilot_server::worker_proxy::outbound_client_builder_with_env;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Local direct HTTP target that counts any direct hit (must stay 0 whenever proxied or failing closed).
    let direct_hits = Arc::new(Mutex::new(0usize));
    let dh = direct_hits.clone();
    let target_router = Router::new().fallback(move || {
        let dh = dh.clone();
        async move {
            *dh.lock().unwrap() += 1;
            Json(json!({"via": "direct"}))
        }
    });
    let target_addr = spawn_mock_worker(target_router).await;
    let target_url = format!("http://{target_addr}/ping");

    // Local mock SOCKS5 proxy requiring user `fixture-user` and raw special-char password `p@ss#word/1`.
    let recorded_atyps: Arc<Mutex<Vec<(u8, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let socks_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socks_addr = socks_listener.local_addr().unwrap();
    let rec = recorded_atyps.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = socks_listener.accept().await {
            let rec = rec.clone();
            tokio::spawn(async move {
                let mut hdr = [0u8; 2];
                if sock.read_exact(&mut hdr).await.is_err() || hdr[0] != 0x05 {
                    return;
                }
                let mut methods = vec![0u8; hdr[1] as usize];
                if sock.read_exact(&mut methods).await.is_err() {
                    return;
                }
                if !methods.contains(&0x02) {
                    let _ = sock.write_all(&[0x05, 0xFF]).await;
                    return;
                }
                if sock.write_all(&[0x05, 0x02]).await.is_err() {
                    return;
                }
                let mut ver_ulen = [0u8; 2];
                if sock.read_exact(&mut ver_ulen).await.is_err() {
                    return;
                }
                let mut user = vec![0u8; ver_ulen[1] as usize];
                if sock.read_exact(&mut user).await.is_err() {
                    return;
                }
                let mut plen = [0u8; 1];
                if sock.read_exact(&mut plen).await.is_err() {
                    return;
                }
                let mut pass = vec![0u8; plen[0] as usize];
                if sock.read_exact(&mut pass).await.is_err() {
                    return;
                }
                if user != b"fixture-user"
                    || !matches!(pass.as_slice(), b"p@ss#word/1" | b"p w" | b"a%41b")
                {
                    let _ = sock.write_all(&[0x01, 0x01]).await;
                    return;
                }
                if sock.write_all(&[0x01, 0x00]).await.is_err() {
                    return;
                }
                let mut req_hdr = [0u8; 4];
                if sock.read_exact(&mut req_hdr).await.is_err() || req_hdr[1] != 0x01 {
                    return;
                }
                let atyp = req_hdr[3];
                let host = match atyp {
                    0x01 => {
                        let mut ip = [0u8; 4];
                        if sock.read_exact(&mut ip).await.is_err() {
                            return;
                        }
                        std::net::Ipv4Addr::from(ip).to_string()
                    }
                    0x03 => {
                        let mut len = [0u8; 1];
                        if sock.read_exact(&mut len).await.is_err() {
                            return;
                        }
                        let mut dom = vec![0u8; len[0] as usize];
                        if sock.read_exact(&mut dom).await.is_err() {
                            return;
                        }
                        String::from_utf8_lossy(&dom).into_owned()
                    }
                    0x04 => {
                        let mut ip = [0u8; 16];
                        if sock.read_exact(&mut ip).await.is_err() {
                            return;
                        }
                        std::net::Ipv6Addr::from(ip).to_string()
                    }
                    _ => return,
                };
                let mut port_buf = [0u8; 2];
                if sock.read_exact(&mut port_buf).await.is_err() {
                    return;
                }
                rec.lock().unwrap().push((atyp, host));
                let _ = sock
                    .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 80])
                    .await;
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 17\r\nConnection: close\r\n\r\n{\"via\":\"socks5p\"}",
                    )
                    .await;
            });
        }
    });

    // Local mock HTTP proxy that returns {"via":"http-proxy"}.
    let http_proxy_hits = Arc::new(Mutex::new(0usize));
    let hph = http_proxy_hits.clone();
    let http_proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_proxy_addr = http_proxy_listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = http_proxy_listener.accept().await {
            let hph = hph.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                *hph.lock().unwrap() += 1;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\nConnection: close\r\n\r\n{\"via\":\"http-proxy\"}",
                    )
                    .await;
            });
        }
    });

    // 1. Both socks5://, socks5h://, and uppercase SOCKS5H:// keep DNS at the proxy (ATYP 0x03)
    //    and accept raw special characters (@, #, /) in the proxy password.
    for scheme in ["socks5", "socks5h", "SOCKS5H"] {
        let env = ProxyEnv::from_lookup(|k| match k {
            "all_proxy" => Some(format!("{scheme}://fixture-user:p@ss#word/1@{socks_addr}")),
            _ => None,
        });
        let client = outbound_client_builder_with_env(env)
            .expect("valid SOCKS5 proxy must build")
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let resp: Value = client
            .get("http://remote.example.test:8080/ping")
            .send()
            .await
            .unwrap_or_else(|e| panic!("{scheme} request should succeed: {e}"))
            .json()
            .await
            .unwrap();
        assert_eq!(resp, json!({"via": "socks5p"}), "scheme={scheme}");
    }
    let seen = recorded_atyps.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "expected 3 SOCKS5 requests, got {seen:?}");
    for (i, (atyp, host)) in seen.iter().enumerate() {
        assert_eq!(
            *atyp, 0x03,
            "request {i} must resolve DNS at proxy (ATYP 0x03), got {seen:?}"
        );
        assert_eq!(host, "remote.example.test");
    }

    // 2. Unreadable or unsupported proxy settings MUST fail closed with 0 direct requests.
    for bad in [
        "socks://127.0.0.1:1080",
        "ftp://127.0.0.1:21",
        "http://127.0.0.1:8080 with space",
    ] {
        let env = ProxyEnv::from_lookup(|k| match k {
            "all_proxy" => Some(bad.to_owned()),
            _ => None,
        });
        assert!(
            outbound_client_builder_with_env(env).is_err(),
            "invalid proxy {bad:?} must fail closed"
        );
    }
    assert_eq!(
        *direct_hits.lock().unwrap(),
        0,
        "0 direct hits on invalid proxies"
    );

    // 3. Lower-case proxy variable wins over upper-case, and REQUEST_METHOD=GET does not bypass it.
    let env_lower_wins = ProxyEnv::from_lookup(|k| match k {
        "http_proxy" => Some(format!("http://{http_proxy_addr}")),
        "HTTP_PROXY" => Some("http://127.0.0.1:1".to_owned()),
        "REQUEST_METHOD" => Some("GET".to_owned()),
        _ => None,
    });
    let client_lower = outbound_client_builder_with_env(env_lower_wins)
        .expect("lower-case http_proxy must win")
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let resp_lower: Value = client_lower
        .get(&target_url)
        .send()
        .await
        .expect("lower-case http_proxy request should succeed")
        .json()
        .await
        .unwrap();
    assert_eq!(resp_lower, json!({"via": "http-proxy"}));
    assert_eq!(
        *direct_hits.lock().unwrap(),
        0,
        "0 direct hits when proxied"
    );
    assert_eq!(*http_proxy_hits.lock().unwrap(), 1);

    // 4. NO_PROXY matching the local target bypasses the proxy and reaches the target directly.
    let env_noproxy = ProxyEnv::from_lookup(|k| match k {
        "http_proxy" => Some(format!("http://{http_proxy_addr}")),
        "no_proxy" => Some(target_addr.ip().to_string()),
        _ => None,
    });
    let client_noproxy = outbound_client_builder_with_env(env_noproxy)
        .expect("NO_PROXY client must build")
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let resp_direct: Value = client_noproxy
        .get(&target_url)
        .send()
        .await
        .expect("NO_PROXY target should connect directly")
        .json()
        .await
        .unwrap();
    assert_eq!(resp_direct, json!({"via": "direct"}));
    assert_eq!(*direct_hits.lock().unwrap(), 1);

    // 5. Wrong SOCKS5 password fails and never leaks the password in the error text.
    let bad_pw_env = ProxyEnv::from_lookup(|k| match k {
        "all_proxy" => Some(format!(
            "socks5h://fixture-user:fixture-secret-leak-check@{socks_addr}"
        )),
        _ => None,
    });
    let client_bad = outbound_client_builder_with_env(bad_pw_env)
        .unwrap()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let err = client_bad
        .get("http://remote.example.test:8080/ping")
        .send()
        .await
        .expect_err("wrong SOCKS5 password must fail");
    let err_text = format!("{err:?} {err}");
    assert!(
        !err_text.contains("fixture-secret-leak-check"),
        "proxy password must never leak in error text: {err_text}"
    );

    // 6. Real process-env REQUEST_METHOD=GET + HTTP_PROXY still uses the proxy through the
    //    server's own builder, and LAN worker calls still bypass invalid proxy env.
    // SAFETY: `pre40_proxies` runs this single env-mutating check at the end of this test;
    // no other test in this integration binary reads HTTP_PROXY or REQUEST_METHOD.
    let _saved_env = SavedProxyEnv::clear();
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("REQUEST_METHOD", "GET");
        std::env::set_var("HTTP_PROXY", format!("http://{http_proxy_addr}"));
    }
    let env_proc = ProxyEnv::from_process_env();
    let client_proc = outbound_client_builder_with_env(env_proc)
        .expect("process env with REQUEST_METHOD + HTTP_PROXY must build")
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let resp_proc: Value = client_proc
        .get(&target_url)
        .send()
        .await
        .expect("REQUEST_METHOD=GET must not bypass HTTP_PROXY")
        .json()
        .await
        .unwrap();
    assert_eq!(resp_proc, json!({"via": "http-proxy"}));
    assert_eq!(
        *direct_hits.lock().unwrap(),
        1,
        "REQUEST_METHOD=GET must cause 0 additional direct hits"
    );
    #[allow(unsafe_code)]
    unsafe {
        std::env::remove_var("REQUEST_METHOD");
        std::env::remove_var("HTTP_PROXY");
        std::env::set_var("ALL_PROXY", "socks://127.0.0.1:1080");
    }
    assert!(
        cashpilot_server::outside::download_client_with_roots(
            false,
            cashpilot_server::outside::download_roots(),
        )
        .is_err(),
        "outside::download_client_with_roots must fail closed on unreadable ALL_PROXY"
    );

    // LAN worker call must STILL succeed directly even while ALL_PROXY is invalid.
    let lan_env = setup_server();
    let lan_worker_router = Router::new().route(
        "/api/proxy-test",
        post(|| async { Json(json!({"exit_ip": "198.51.100.42", "country": "US", "ms": 12})) }),
    );
    let lan_worker_addr = spawn_mock_worker(lan_worker_router).await;
    let (lan_wid, lan_pid) = seed_worker_and_proxy(
        &lan_env.store,
        &format!("http://{lan_worker_addr}"),
        113,
        113,
    );
    let (lan_status, lan_body) = req_json(
        &lan_env.app,
        &lan_env.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{lan_pid}/test?worker_id={lan_wid}"),
        None,
    )
    .await;
    assert_eq!(
        lan_status,
        StatusCode::OK,
        "LAN worker call must bypass invalid ALL_PROXY: {lan_body}"
    );
    #[allow(unsafe_code)]
    unsafe {
        std::env::remove_var("ALL_PROXY");
    }

    // 7. Finding B: non-UTF-8 proxy env var fails closed in BOTH server clients and collectors-live
    //    with 0 direct hits.
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        let hits_before = *direct_hits.lock().unwrap();
        let non_utf8_env = ProxyEnv::from_os_lookup(|k| match k {
            "http_proxy" => Some(std::ffi::OsString::from_vec(
                b"http://user:\xf1@127.0.0.1:8080".to_vec(),
            )),
            _ => None,
        });
        assert!(
            outbound_client_builder_with_env(non_utf8_env.clone()).is_err(),
            "non-UTF-8 proxy env must fail closed in server outbound client"
        );
        let live_client = cashpilot_collectors_live::HttpClient::new(Duration::from_secs(3))
            .with_proxy_env(non_utf8_env);
        assert!(
            live_client
                .get(&target_url, &[], None, false)
                .await
                .is_err(),
            "non-UTF-8 proxy env must fail closed in collectors-live HttpClient"
        );
        assert_eq!(
            *direct_hits.lock().unwrap(),
            hits_before,
            "non-UTF-8 proxy env must cause 0 direct hits"
        );
    }

    // 8. Finding C: space in proxy password works as in 3.x.
    let space_pw_env = ProxyEnv::from_lookup(|k| match k {
        "all_proxy" => Some(format!("socks5://fixture-user:p w@{socks_addr}")),
        _ => None,
    });
    let client_space = outbound_client_builder_with_env(space_pw_env)
        .expect("space in proxy password must build")
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let resp_space: Value = client_space
        .get("http://remote.example.test:8080/ping")
        .send()
        .await
        .expect("space in proxy password must succeed")
        .json()
        .await
        .unwrap();
    assert_eq!(resp_space, json!({"via": "socks5p"}));

    // 9. Finding G: percent-encoded `%41` (`a%2541b`) must NOT be decoded twice to `aAb`.
    let pct_pw_env = ProxyEnv::from_lookup(|k| match k {
        "all_proxy" => Some(format!("socks5://fixture-user:a%2541b@{socks_addr}")),
        _ => None,
    });
    let client_pct = outbound_client_builder_with_env(pct_pw_env)
        .expect("percent-encoded % in proxy password must build")
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let resp_pct: Value = client_pct
        .get("http://remote.example.test:8080/ping")
        .send()
        .await
        .expect("literal a%41b password must be sent without double-decoding")
        .json()
        .await
        .unwrap();
    assert_eq!(resp_pct, json!({"via": "socks5p"}));

    // 10. Finding H: NO_PROXY=* turns all proxies off even if ALL_PROXY is unreadable.
    let star_env = ProxyEnv::from_lookup(|k| match k {
        "all_proxy" => Some("socks://127.0.0.1:1080".to_owned()),
        "no_proxy" => Some("*".to_owned()),
        _ => None,
    });
    let client_star = outbound_client_builder_with_env(star_env)
        .expect("NO_PROXY=* must allow client build even when ALL_PROXY is unsupported")
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let resp_star: Value = client_star
        .get(&target_url)
        .send()
        .await
        .expect("NO_PROXY=* must reach target directly")
        .json()
        .await
        .unwrap();
    assert_eq!(resp_star, json!({"via": "direct"}));

    // 11. Finding J: `@` in a proxy URL path (`http://127.0.0.1:8080/x@y`) keeps host `127.0.0.1`.
    let parsed_path_at =
        cashpilot_collectors_live::proxy::parse_reqwest_proxy_url("http://127.0.0.1:8080/x@y")
            .expect("path @ must parse");
    assert_eq!(parsed_path_at.host_str(), Some("127.0.0.1"));
    assert_eq!(parsed_path_at.port(), Some(8080));
    let parsed_path_port =
        cashpilot_collectors_live::proxy::parse_reqwest_proxy_url("http://127.0.0.1:8080/x@y:1")
            .expect("path @ with a port must parse");
    assert_eq!(parsed_path_port.host_str(), Some("127.0.0.1"));
    assert_eq!(parsed_path_port.port(), Some(8080));

    // 12. Nit a: line break in proxy host must be refused (as in 3.x / httpx).
    for bad_nl in ["http://h.te\nst:8080", "http://h.te\rst:8080"] {
        assert!(
            cashpilot_collectors_live::proxy::parse_reqwest_proxy_url(bad_nl).is_err(),
            "line break in proxy host {bad_nl:?} must be refused"
        );
    }
}

#[tokio::test]
async fn expired_pending_restore_kept_by_every_heartbeat_and_freed_only_by_owner_forget() {
    let env = setup_server();

    let worker_a_router = Router::new().route(
        "/api/containers/{slug}/restore",
        post(|| async {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail": "busy"})),
            )
        }),
    );
    let addr_a = spawn_mock_worker(worker_a_router).await;

    let box_b_calls = Arc::new(Mutex::new(0usize));
    let box_b_calls_c = box_b_calls.clone();
    let worker_b_router = Router::new().route(
        "/api/containers/{slug}/restore",
        post(move || {
            let box_b_calls_c = box_b_calls_c.clone();
            async move {
                *box_b_calls_c.lock().unwrap() += 1;
                Json(json!({
                    "status": "restored",
                    "container_id": "cid-b-1",
                    "files": 1,
                    "targets": ["/var/lib/mysterium-node"],
                    "started": true
                }))
            }
        }),
    );
    let addr_b = spawn_mock_worker(worker_b_router).await;

    let key_a_enc = env
        .store
        .fernet()
        .encrypt_value("fixture-key-a-matrix")
        .unwrap();
    let key_b_enc = env
        .store
        .fernet()
        .encrypt_value("fixture-key-b-matrix")
        .unwrap();
    let si = json!({
        "docker_available": true,
        "containers_listed": true,
        "features": ["instances", "state_backup", "state_restore", "isolation_default", "fence_gated"]
    })
    .to_string();
    let (wid_a, wid_b) = (110i64, 111i64);
    env.store
        .with_connection(|c| -> rusqlite::Result<()> {
            c.execute(
                "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, system_info, api_key_enc, key_confirmed)
                 VALUES (?1, 'box-a', ?2, 'cid-box-a-m', 'online', datetime('now'), ?3, ?4, 1)",
                rusqlite::params![wid_a, format!("http://{addr_a}"), &si, &key_a_enc],
            )?;
            c.execute(
                "INSERT INTO workers (id, name, url, client_id, status, last_heartbeat, system_info, api_key_enc, key_confirmed)
                 VALUES (?1, 'box-b', ?2, 'cid-box-b-m', 'online', datetime('now'), ?3, ?4, 1)",
                rusqlite::params![wid_b, format!("http://{addr_b}"), &si, &key_b_enc],
            )?;
            Ok(())
        })
        .unwrap();

    let mut meta = serde_json::Map::new();
    meta.insert("slug".into(), Value::String("mysterium".into()));
    meta.insert("worker".into(), Value::String("origin-box".into()));
    meta.insert("targets".into(), json!(["/var/lib/mysterium-node"]));
    let bundle = cashpilot_backup::seal(
        b"fixture-restore-matrix-payload",
        cashpilot_backup::SealTarget::Passphrase(BUNDLE_WORDS),
        meta,
    )
    .unwrap();

    let upload = |bytes: Vec<u8>| {
        let app = env.app.clone();
        let cookie = env.owner_cookie.clone();
        async move {
            let resp = app
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/api/restore/upload")
                        .header(header::HOST, "localhost")
                        .header(header::ORIGIN, "http://localhost")
                        .header(header::COOKIE, cookie)
                        .header(header::CONTENT_TYPE, "application/octet-stream")
                        .body(Body::from(bytes))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body: Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap())
                    .unwrap();
            body["upload_id"].as_str().unwrap().to_owned()
        }
    };

    // 1. Box A fails with 503 -> creates pending row.
    let up_a = upload(bundle.clone()).await;
    let (st_a, _) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        "/api/restore",
        Some(json!({
            "upload_id": up_a,
            "worker_id": wid_a,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": BUNDLE_WORDS,
            "step_up_password": TYPED_BY_OWNER,
            "mode": "move"
        })),
    )
    .await;
    assert_eq!(st_a, StatusCode::SERVICE_UNAVAILABLE);

    let send_hb_a = |docker_ok: bool, listed: bool, containers: Value| {
        let app = env.app.clone();
        let url_a = format!("http://{addr_a}");
        async move {
            let hb = json!({
                "name": "box-a",
                "client_id": "cid-box-a-m",
                "url": url_a,
                "containers": containers,
                "apps": [],
                "system_info": {
                    "docker_available": docker_ok,
                    "containers_listed": listed,
                    "features": ["instances", "state_backup", "state_restore", "isolation_default", "fence_gated"]
                }
            });
            let resp = app
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/api/workers/heartbeat")
                        .header(header::AUTHORIZATION, "Bearer fixture-key-a-matrix")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(hb.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }
    };

    // 2. 6-hour boundary check: a 5-minute-old row (300 s > 60 s, < 21600 s) must NOT be deleted
    //    even on a complete empty heartbeat, and `status: "missing"` must not settle it to restore.
    env.store
        .with_connection(|c| {
            c.execute(
                "UPDATE device_identities SET last_seen = datetime('now', '-300 seconds')
                 WHERE worker_id = ?1 AND slug = 'mysterium' AND kind = 'backup'",
                [wid_a],
            )
        })
        .unwrap();
    send_hb_a(
        true,
        true,
        json!([{"slug": "mysterium", "status": "missing"}]),
    )
    .await;
    send_hb_a(true, true, json!([])).await;
    let src_5m: Option<String> = env
        .store
        .with_connection(|c| {
            use rusqlite::OptionalExtension as _;
            c.query_row(
                "SELECT source FROM device_identities WHERE worker_id = ?1 AND slug = 'mysterium' AND kind = 'backup'",
                [wid_a],
                |r| r.get(0),
            )
            .optional()
        })
        .unwrap();
    assert_eq!(
        src_5m.as_deref(),
        Some("pending"),
        "5-minute-old pending row must survive (6 hours cannot shrink to 60 seconds)"
    );

    // 3. Age the row past 6 hours (7 hours = 25200 seconds).
    //    No heartbeat ever deletes a pending row automatically (matches 3.x): every heartbeat
    //    shape from the re-check matrix keeps the row and keeps box B blocked with 409.
    env.store
        .with_connection(|c| {
            c.execute(
                "UPDATE device_identities SET last_seen = datetime('now', '-25200 seconds')
                 WHERE worker_id = ?1 AND slug = 'mysterium' AND kind = 'backup'",
                [wid_a],
            )
        })
        .unwrap();

    let send_hb_a_extra = |docker_ok: bool, listed: bool, containers: Value, extra: Value| {
        let app = env.app.clone();
        let url_a = format!("http://{addr_a}");
        async move {
            let mut si = json!({
                "docker_available": docker_ok,
                "containers_listed": listed,
                "proxied_listed": true,
                "routes_read": true,
                "features": ["instances", "state_backup", "state_restore", "isolation_default", "fence_gated"]
            });
            if let Some(m) = extra.as_object() {
                for (k, v) in m {
                    si[k] = v.clone();
                }
            }
            let hb = json!({
                "name": "box-a",
                "client_id": "cid-box-a-m",
                "url": url_a,
                "containers": containers,
                "apps": [],
                "system_info": si
            });
            let resp = app
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/api/workers/heartbeat")
                        .header(header::AUTHORIZATION, "Bearer fixture-key-a-matrix")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(hb.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }
    };

    // An ordinary deploy of the same service on box A saves a record and runs a container.
    // It proves nothing about the backup, so the claim stays open.
    let spec = env
        .store
        .fernet()
        .encrypt_value(&json!({"image": "mysteriumnetwork/myst"}).to_string())
        .unwrap();
    env.store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('mysterium', ?1, ?2)",
                rusqlite::params![wid_a, spec],
            )
        })
        .unwrap();

    let keep_cases = [
        (
            "running_with_deployment_record",
            true,
            true,
            json!([{"slug": "mysterium", "status": "running"}]),
            json!({}),
        ),
        (
            "routed_running",
            true,
            true,
            json!([]),
            json!({"proxied": [{"proxy_id": 7, "slug": "mysterium", "status": "running", "routed": true}]}),
        ),
        (
            "routed_created",
            true,
            true,
            json!([]),
            json!({"proxied": [{"proxy_id": 7, "slug": "mysterium", "status": "created", "routed": true}]}),
        ),
        (
            "proxied_listed_false",
            true,
            true,
            json!([]),
            json!({"proxied_listed": false}),
        ),
        (
            "routes_read_false",
            true,
            true,
            json!([]),
            json!({"routes_read": false}),
        ),
        (
            "proxied_malformed",
            true,
            true,
            json!([]),
            json!({"proxied": "x"}),
        ),
        (
            "created",
            true,
            true,
            json!([{"slug": "mysterium", "status": "created"}]),
            json!({}),
        ),
        (
            "exited",
            true,
            true,
            json!([{"slug": "mysterium", "status": "exited"}]),
            json!({}),
        ),
        (
            "restarting",
            true,
            true,
            json!([{"slug": "mysterium", "status": "restarting"}]),
            json!({}),
        ),
        (
            "paused",
            true,
            true,
            json!([{"slug": "mysterium", "status": "paused"}]),
            json!({}),
        ),
        (
            "no_status",
            true,
            true,
            json!([{"slug": "mysterium"}]),
            json!({}),
        ),
        (
            "slug_with_space",
            true,
            true,
            json!([{"slug": " mysterium", "status": "exited"}]),
            json!({}),
        ),
        (
            "slug_unknown",
            true,
            true,
            json!([{"slug": "unknown", "status": "exited", "name": "cashpilot-mysterium"}]),
            json!({}),
        ),
        (
            "restoring_helper_only",
            true,
            true,
            json!([]),
            json!({"fence_paused": ["mysterium"]}),
        ),
        (
            "listed_as_missing",
            true,
            true,
            json!([{"slug": "mysterium", "status": "missing"}]),
            json!({}),
        ),
        ("partial", true, false, json!([]), json!({})),
        ("no_docker", false, true, json!([]), json!({})),
        (
            "malformed",
            true,
            true,
            json!([{"status": "exited"}]),
            json!({}),
        ),
        ("empty_list", true, true, json!([]), json!({})),
    ];

    // Reuse one uploaded bundle across all 409 checks and the final 200 after owner Forget.
    let up_b = upload(bundle).await;
    for (label, docker_ok, listed, containers, extra) in keep_cases {
        send_hb_a_extra(docker_ok, listed, containers, extra).await;
        let src: Option<String> = env
            .store
            .with_connection(|c| {
                use rusqlite::OptionalExtension as _;
                c.query_row(
                    "SELECT source FROM device_identities WHERE worker_id = ?1 AND slug = 'mysterium' AND kind = 'backup'",
                    [wid_a],
                    |r| r.get(0),
                )
                .optional()
            })
            .unwrap();
        assert_eq!(
            src.as_deref(),
            Some("pending"),
            "case {label}: heartbeat must leave pending row intact"
        );
        let (st_b, body_b) = req_json(
            &env.app,
            &env.owner_cookie,
            Method::POST,
            "/api/restore",
            Some(json!({
                "upload_id": up_b,
                "worker_id": wid_b,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": BUNDLE_WORDS,
                "step_up_password": TYPED_BY_OWNER,
                "mode": "move"
            })),
        )
        .await;
        assert_eq!(
            st_b,
            StatusCode::CONFLICT,
            "case {label}: box B must still get 409: {body_b}"
        );
    }
    assert_eq!(
        *box_b_calls.lock().unwrap(),
        0,
        "box B must get 0 calls while pending row exists"
    );

    // 4. Owner Forget (`DELETE /api/identities/{id}`) answers 409 when young and 200 after 6 hours,
    //    which then frees box B to succeed with 200 and 1 worker call.
    let row_id: i64 = env
        .store
        .with_connection(|c| {
            c.query_row(
                "SELECT id FROM device_identities WHERE worker_id = ?1 AND slug = 'mysterium' AND kind = 'backup'",
                [wid_a],
                |r| r.get(0),
            )
        })
        .unwrap();
    env.store
        .with_connection(|c| {
            c.execute(
                "UPDATE device_identities SET last_seen = datetime('now', '-60 seconds') WHERE id = ?1",
                [row_id],
            )
        })
        .unwrap();
    let (forget_young, _) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::DELETE,
        &format!("/api/identities/{row_id}"),
        None,
    )
    .await;
    assert_eq!(
        forget_young,
        StatusCode::CONFLICT,
        "young pending row cannot be forgotten yet"
    );

    env.store
        .with_connection(|c| {
            c.execute(
                "UPDATE device_identities SET last_seen = datetime('now', '-25200 seconds') WHERE id = ?1",
                [row_id],
            )
        })
        .unwrap();
    let (forget_old, forget_body) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::DELETE,
        &format!("/api/identities/{row_id}"),
        None,
    )
    .await;
    assert_eq!(
        forget_old,
        StatusCode::OK,
        "owner Forget after 6h must succeed: {forget_body}"
    );

    let (st_b_ok, body_b_ok) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        "/api/restore",
        Some(json!({
            "upload_id": up_b,
            "worker_id": wid_b,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": BUNDLE_WORDS,
            "step_up_password": TYPED_BY_OWNER,
            "mode": "move"
        })),
    )
    .await;
    assert_eq!(
        st_b_ok,
        StatusCode::OK,
        "box B restore must succeed after owner Forget: {body_b_ok}"
    );
    assert_eq!(*box_b_calls.lock().unwrap(), 1);
}

#[tokio::test]
async fn readd_of_removing_copy_keeps_removing_when_unconfirmed_and_deletes_when_confirmed() {
    let env = setup_server();
    let remove_entered = Arc::new(Notify::new());
    let remove_release = Arc::new(Notify::new());
    let start_called = Arc::new(Notify::new());
    let re = remove_entered.clone();
    let rr = remove_release.clone();
    let sc = start_called.clone();
    let worker_router = Router::new().fallback(move |m: Method, uri: axum::http::Uri| {
        let re = re.clone();
        let rr = rr.clone();
        let sc = sc.clone();
        async move {
            let p = uri.path();
            if m == Method::GET {
                (
                    StatusCode::OK,
                    Json(json!({"proxied_only": false, "expected_container": "none"})),
                )
            } else if p.ends_with("/start-checked") || p.ends_with("/start") {
                sc.notify_one();
                (StatusCode::OK, Json(json!({"status": "started"})))
            } else if p.ends_with("/remove") || m == Method::DELETE {
                re.notify_one();
                rr.notified().await;
                (StatusCode::OK, Json(json!({"status": "removed"})))
            } else {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"detail": "refused by worker"})),
                )
            }
        }
    });
    let addr = spawn_mock_worker(worker_router).await;
    let (wid, pid) = seed_worker_and_proxy(&env.store, &format!("http://{addr}"), 112, 112);

    // Case 1 (Finding 3): copy was stopped_by_cap=1 AND has removing_since set; repeated add
    // refused with 400 MUST keep the row and restore BOTH `removing_since` and `stopped_by_cap=1`.
    let prior_ts = "2026-12-25 10:00:00";
    env.store
        .with_connection(|c| {
            c.execute(
                "INSERT INTO proxied_copies (proxy_id, worker_id, slug, stopped_by_cap, removing_since, acknowledged)
                 VALUES (?1, ?2, 'honeygain', 1, ?3, '[]')",
                rusqlite::params![pid, wid, prior_ts],
            )
        })
        .unwrap();

    let (add_status_1, _) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::POST,
        &format!("/api/proxies/{pid}/copies"),
        Some(json!({
            "worker_id": wid,
            "slug": "honeygain",
            "acknowledged": ["account_risk", "reduced_isolation"]
        })),
    )
    .await;
    assert_eq!(add_status_1, StatusCode::BAD_REQUEST);

    let (removing_after_1, stopped_after_1): (Option<String>, i64) = env
        .store
        .with_connection(|c| {
            c.query_row(
                "SELECT removing_since, stopped_by_cap FROM proxied_copies WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = 'honeygain'",
                rusqlite::params![pid, wid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(
        removing_after_1.as_deref(),
        Some(prior_ts),
        "unconfirmed removing copy must keep its row and restore removing_since on refused re-add"
    );
    assert_eq!(
        stopped_after_1, 1,
        "unconfirmed removing copy must also restore stopped_by_cap on refused re-add"
    );

    // If the worker then refuses the removal (clearing removing_since) and the proxy is uncapped,
    // a heartbeat reporting the copy exited must start it again because stopped_by_cap was preserved.
    env.store
        .with_connection(|c| {
            c.execute(
                "UPDATE proxied_copies SET removing_since = NULL WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = 'honeygain'",
                rusqlite::params![pid, wid],
            )
        })
        .unwrap();
    let hb_lift = json!({
        "name": "box-1",
        "client_id": "cid-box-1",
        "url": format!("http://{addr}"),
        "containers": [],
        "apps": [],
        "system_info": {
            "docker_available": true,
            "containers_listed": true,
            "proxied_listed": true,
            "features": ["proxy_tunnel", "proxied_isolation", "proxied_if_running"],
            "proxied": [{"proxy_id": pid, "slug": "honeygain", "status": "exited", "tunnel_status": "exited"}]
        }
    });
    let hb_lift_resp = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, "Bearer fixture-worker-key")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb_lift.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hb_lift_resp.status(), StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(5), start_called.notified())
        .await
        .expect(
            "preserved stopped_by_cap must restart copy once removal is refused and cap lifted",
        );

    // Re-arm removing_since and seed an active device_identities row for Case 2 (Finding 2).
    let enc_dev = env
        .store
        .fernet()
        .encrypt_value("fixture-dev-id-112")
        .unwrap();
    let dev_id: i64 = env
        .store
        .with_connection(|c| -> rusqlite::Result<i64> {
            c.execute(
                "UPDATE proxied_copies SET removing_since = ?3 WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = 'honeygain'",
                rusqlite::params![pid, wid, prior_ts],
            )?;
            c.execute(
                "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source, status)
                 VALUES ('honeygain', ?1, ?2, 'device_id', 'dev-112', ?3, 'worker', 'active')",
                rusqlite::params![wid, format!("p{pid}"), &enc_dev],
            )?;
            Ok(c.last_insert_rowid())
        })
        .unwrap();

    let (del_blocked, _) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::DELETE,
        &format!("/api/proxies/{pid}"),
        None,
    )
    .await;
    assert_eq!(
        del_blocked,
        StatusCode::CONFLICT,
        "proxy delete must still be blocked while unconfirmed copy row remains"
    );

    // Case 2 (Finding 2): heartbeat triggers queue_copy_removals which holds copy_lock while removing on worker;
    // concurrent re-add clears removing_since and waits on copy_lock; worker confirms removal, then
    // refuses the new add with 400 -> row MUST be deleted, device_identities retired, Forget=200, proxy delete=200.
    let hb = json!({
        "name": "box-1",
        "client_id": "cid-box-1",
        "url": format!("http://{addr}"),
        "containers": [],
        "apps": [],
        "system_info": {
            "docker_available": true,
            "containers_listed": true,
            "proxied_listed": true,
            "features": ["proxy_tunnel", "proxied_isolation", "proxied_if_running"],
            "proxied": [{"proxy_id": pid, "slug": "honeygain", "status": "running"}]
        }
    });
    let hb_resp = env
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/workers/heartbeat")
                .header(header::AUTHORIZATION, "Bearer fixture-worker-key")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(hb.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(hb_resp.status(), StatusCode::OK);

    tokio::time::timeout(Duration::from_secs(5), remove_entered.notified())
        .await
        .expect("heartbeat removal retry should reach mock worker");

    let app_add = env.app.clone();
    let cookie_add = env.owner_cookie.clone();
    let add_task = tokio::spawn(async move {
        req_json(
            &app_add,
            &cookie_add,
            Method::POST,
            &format!("/api/proxies/{pid}/copies"),
            Some(json!({
                "worker_id": wid,
                "slug": "honeygain",
                "acknowledged": ["account_risk", "reduced_isolation"]
            })),
        )
        .await
    });

    // Wait until copy add clears removing_since under proxy lock and blocks on copy_lock.
    for _ in 0..80 {
        let cleared: bool = env
            .store
            .with_connection(|c| {
                c.query_row(
                    "SELECT removing_since IS NULL FROM proxied_copies WHERE proxy_id = ?1 AND worker_id = ?2 AND slug = 'honeygain'",
                    rusqlite::params![pid, wid],
                    |r| r.get(0),
                )
            })
            .unwrap();
        if cleared {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Let worker confirm the removal; then copy add runs, gets 400, and must run full removal cleanup.
    remove_release.notify_one();
    let (add_status_2, _) = tokio::time::timeout(Duration::from_secs(5), add_task)
        .await
        .expect("re-add should complete after removal finishes")
        .unwrap();
    assert_eq!(add_status_2, StatusCode::BAD_REQUEST);

    let (remaining, id_status): (i64, String) = env
        .store
        .with_connection(|c| {
            let rem = c.query_row(
                "SELECT COUNT(*) FROM proxied_copies WHERE proxy_id = ?1",
                [pid],
                |r| r.get(0),
            )?;
            let st = c.query_row(
                "SELECT status FROM device_identities WHERE id = ?1",
                [dev_id],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((rem, st))
        })
        .unwrap();
    assert_eq!(
        remaining, 0,
        "refused re-add after confirmed removal must not leave a stale proxied_copies row"
    );
    assert_eq!(
        id_status, "retired",
        "confirmed removal cleanup on refused re-add must retire device_identities"
    );

    let (forget_status, forget_body) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::DELETE,
        &format!("/api/identities/{dev_id}"),
        None,
    )
    .await;
    assert_eq!(
        forget_status,
        StatusCode::OK,
        "Forget on retired copy identity must return 200: {forget_body}"
    );

    let (del_status, del_body) = req_json(
        &env.app,
        &env.owner_cookie,
        Method::DELETE,
        &format!("/api/proxies/{pid}"),
        None,
    )
    .await;
    assert_eq!(
        del_status,
        StatusCode::OK,
        "proxy delete must succeed after confirmed removal + refused re-add cleaned the row: {del_body}"
    );
}

/// The read-only key feeds widgets on other machines, and an exit IP can be the owner's home
/// address.
#[tokio::test]
async fn the_read_only_key_does_not_see_where_a_service_leaves_from() {
    const EXIT: &str = "203.0.113.9";
    let env = setup_server();
    let (wid, pid) = seed_worker_and_proxy(&env.store, "http://127.0.0.1:9", 31, 32);
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = ?2",
            rusqlite::params![
                json!({
                    "docker_available": true,
                    "containers_listed": true,
                    "proxied_listed": true,
                    "proxied": [{
                        "slug": "honeygain", "proxy_id": pid, "status": "running", "routed": true,
                        "exit_ip": EXIT, "exit_country": "ES", "tunnel_status": "running"
                    }]
                })
                .to_string(),
                wid
            ],
        )
        .unwrap()
    });
    let path = "/api/services/deployed";
    let detail = |rows: &Value| {
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["slug"] == "honeygain")
            .unwrap_or_else(|| panic!("the service is listed: {rows}"));
        assert_eq!(row["instance_details"].as_array().unwrap().len(), 1);
        row["instance_details"][0].clone()
    };

    let (status, rows) = req_json(&env.app, &env.owner_cookie, Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK, "{rows}");
    let route = &detail(&rows)["route"];
    assert_eq!(route["proxy_id"], pid, "{route}");
    assert_eq!(route["exit_ip"], EXIT, "{route}");

    let request = Request::get(path)
        .header(header::AUTHORIZATION, format!("Bearer {READONLY_KEY}"))
        .body(Body::empty())
        .unwrap();
    let answer = env.app.clone().oneshot(request).await.unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    let bytes = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    let rows: Value = serde_json::from_slice(&bytes).unwrap();
    let seen = detail(&rows);
    assert_eq!(seen["status"], "running");
    assert!(seen.get("route").is_none(), "{seen}");
    assert!(!rows.to_string().contains(EXIT), "{rows}");
}

/// The auth key goes to the login server, so a new server never gets the stored one.
#[tokio::test]
async fn a_new_login_server_needs_the_auth_key_again() {
    const STORED: &str = "fixture-stored-auth";
    const TYPED: &str = "fixture-typed-auth";
    const SERVER: &str = "https://headscale.example.org";
    const OTHER: &str = "https://other.example.org";
    let env = setup_server();
    let (_, pid) = seed_worker_and_proxy(&env.store, "http://127.0.0.1:9", 33, 34);
    let save = |server: &str| {
        let definition = json!({
            "name": "Exit A", "kind": "tailscale", "host": "", "port": 0, "username": "",
            "password": "", "auth_key": STORED, "wg_config": "", "exit_node": "exit-a",
            "login_server": server, "rotating": false, "cap_gb": null,
            "cap_threshold_pct": 90, "reset_day": null
        });
        let encrypted = env
            .store
            .fernet()
            .encrypt_value(&definition.to_string())
            .unwrap();
        env.store.with_connection(|c| {
            c.execute(
                "UPDATE proxies SET definition_encrypted = ?1 WHERE id = ?2",
                rusqlite::params![encrypted, pid],
            )
            .unwrap()
        });
    };
    let stored = || -> Value {
        let encrypted: String = env.store.with_connection(|c| {
            c.query_row(
                "SELECT definition_encrypted FROM proxies WHERE id = ?1",
                [pid],
                |r| r.get(0),
            )
            .unwrap()
        });
        serde_json::from_str(&env.store.fernet().decrypt_value(&encrypted).unwrap()).unwrap()
    };
    let path = format!("/api/proxies/{pid}");
    let edit = |body: Value| {
        req_json(
            &env.app,
            &env.owner_cookie,
            Method::PATCH,
            &path,
            Some(body),
        )
    };

    // To a server of one's own, to another one, and back to Tailscale's own.
    for (from, to) in [("", SERVER), (SERVER, OTHER), (SERVER, "")] {
        for typed in [json!({}), json!({"auth_key": ""})] {
            save(from);
            let mut body = typed;
            body["login_server"] = json!(to);
            let (status, answer) = edit(body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{from:?} {to:?}: {answer}");
            let text = answer["detail"].as_str().unwrap();
            assert!(
                text.starts_with("The login server changed, so type the auth key again."),
                "{text}"
            );
            assert_eq!(stored()["login_server"], from, "nothing was saved");
        }
        let (status, answer) = edit(json!({"login_server": to, "auth_key": TYPED})).await;
        assert_eq!(status, StatusCode::OK, "{from:?} {to:?}: {answer}");
        assert!(stored()["auth_key"] == TYPED);
        assert_eq!(stored()["login_server"], to);
    }

    // An edit that keeps the server keeps the key, whatever else it changes.
    for body in [
        json!({"name": "Exit B", "exit_node": "exit-b"}),
        json!({"name": "Exit B", "exit_node": "exit-b", "login_server": SERVER, "auth_key": ""}),
    ] {
        save(SERVER);
        let (status, answer) = edit(body).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert!(!answer.to_string().contains(STORED), "{answer}");
        let now = stored();
        assert!(now["auth_key"] == STORED);
        assert_eq!(now["login_server"], SERVER);
        assert_eq!(now["exit_node"], "exit-b");
    }
}
