//! End-to-end HTTP tests for `GET /api/services/deployed` and
//! `POST /api/services/{slug}/drift/ignore` (`app/main.py:4645-5030`).

use std::sync::Arc;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

fn runtime_token(tag: &str) -> String {
    format!("cp-test-{tag}-{}", std::process::id())
}

struct TestEnv {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: Router,
    admin_key: String,
    reader_key: String,
    fleet_key: String,
    viewer_cookie: String,
    writer_cookie: String,
}

fn setup_env() -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let secret = Secret::new(runtime_token("session"));
    let admin_key = runtime_token("admin");
    let reader_key = runtime_token("reader");
    let fleet_key = runtime_token("fleet");

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: secret,
        bearer: BearerKeys {
            admin: Some(Secret::new(admin_key.clone())),
            readonly: Some(Secret::new(reader_key.clone())),
            fleet: Some(Secret::new(fleet_key.clone())),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 30,
        trusted_proxy: false,
        scheduler: None,
        fixed_now: Some(Utc.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap()),
    })
    .unwrap();

    // Seed viewer and writer users so we can test role enforcement with real sessions.
    let (viewer_id, writer_id) = store
        .with_connection(|conn| -> rusqlite::Result<(i64, i64)> {
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('viewer1', 'unused', 'viewer')",
                [],
            )?;
            let vid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO users (username, password, role) VALUES ('writer1', 'unused', 'writer')",
                [],
            )?;
            let wid = conn.last_insert_rowid();
            Ok((vid, wid))
        })
        .unwrap();

    let viewer_cookie = format!(
        "cashpilot_session={}",
        routers
            .auth
            .sessions
            .create_token(viewer_id, "viewer1", Role::Viewer)
    );
    let writer_cookie = format!(
        "cashpilot_session={}",
        routers
            .auth
            .sessions
            .create_token(writer_id, "writer1", Role::Writer)
    );

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        admin_key,
        reader_key,
        fleet_key,
        viewer_cookie,
        writer_cookie,
    }
}

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    cookie: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(key) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    if let Some(c) = cookie {
        builder = builder.header(header::COOKIE, c);
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn deployed_empty_returns_empty_array_and_enforces_reader_auth() {
    let env = setup_env();

    // Anonymous -> 401
    let (status, _) = send(&env.app, Method::GET, "/api/services/deployed", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Fleet key -> 403
    let (status, _) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        Some(&env.fleet_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Reader -> 200 []
    let (status, body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        Some(&env.reader_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
}

#[tokio::test]
async fn drift_ignore_mutes_deployed_drift_end_to_end_and_unmutes_on_fingerprint_change() {
    let env = setup_env();

    let containers = json!([{
        "slug": "bitping",
        "name": "cashpilot-bitping",
        "status": "running",
        "image": "bitping/bitpingd:latest",
        "cpu_percent": 1.25,
        "memory_mb": 42.5,
        "deployed_by": "worker",
        "instance": 1,
        "shape": {
            "cap_add": [],
            "devices": [],
            "mounts": ["/root/.bitpingd"],
            "env_keys": ["BITPING_EMAIL", "BITPING_PASSWORD"],
            "ports": [],
            "image": "bitping/bitpingd:latest"
        }
    }]);
    let sys_info = json!({
        "docker_available": true,
        "arch": "x86_64",
        "proxied_copies": [{
            "slug": "honeygain",
            "name": "cashpilot-honeygain-routed",
            "status": "running",
            "routed": true,
            "proxy_id": 9,
            "exit_ip": "198.51.100.7",
            "exit_country": "DE",
            "tunnel_status": "up"
        }]
    });
    let worker_id: i64 = env
        .store
        .with_connection(|conn| -> rusqlite::Result<i64> {
            conn.execute(
                "INSERT INTO workers (client_id, name, status, url, containers, apps, system_info) \
                 VALUES ('local-cid', 'local', 'online', 'http://127.0.0.1:8081', ?1, '[]', ?2)",
                rusqlite::params![containers.to_string(), sys_info.to_string()],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();

    // 1. Before ignore: bitping reports exact 3.x NET_RAW drift; owner sees routed exit_ip.
    let (status, body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = body.as_array().expect("array");
    let bp = rows
        .iter()
        .find(|r| r["slug"] == "bitping")
        .expect("bitping row");
    assert_eq!(bp["container_status"], json!("running"));
    assert_eq!(bp["cpu"], json!("1.25"));
    assert_eq!(bp["memory"], json!("42.5 MB"));
    assert_eq!(
        bp["instance_details"][0]["drift"],
        json!(["missing NET_RAW, which the catalog now grants; the container was made without it"])
    );
    assert_eq!(bp["instance_details"][0]["drift_has_record"], json!(false));

    let hg = rows
        .iter()
        .find(|r| r["slug"] == "honeygain")
        .expect("honeygain row");
    assert_eq!(
        hg["instance_details"][0]["route"]["exit_ip"],
        json!("198.51.100.7")
    );

    // Reader token never sees `route` (app/main.py:4710).
    let (status, reader_body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        Some(&env.reader_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let hg_reader = reader_body
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slug"] == "honeygain")
        .unwrap();
    assert!(hg_reader["instance_details"][0].get("route").is_none());

    // 2. Owner mutes bitping drift on this worker -> 200 {"status":"ignored"}.
    let ignore_path = format!("/api/services/bitping/drift/ignore?worker_id={worker_id}");
    let (status, body) = send(
        &env.app,
        Method::POST,
        &ignore_path,
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "status": "ignored" }));

    // 3. Subsequent /api/services/deployed omits drift for bitping.
    let (status, body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bp_after = body
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slug"] == "bitping")
        .unwrap();
    assert!(bp_after["instance_details"][0].get("drift").is_none());

    // 4. Stale fingerprint in drift_ignored causes drift to show again.
    env.store
        .ignore_drift("bitping", worker_id, "0000000000000000")
        .unwrap();
    let (status, body) = send(
        &env.app,
        Method::GET,
        "/api/services/deployed",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bp_stale = body
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["slug"] == "bitping")
        .unwrap();
    assert_eq!(
        bp_stale["instance_details"][0]["drift"],
        json!(["missing NET_RAW, which the catalog now grants; the container was made without it"])
    );
}

#[tokio::test]
async fn drift_ignore_validates_roles_slug_and_query_params() {
    let env = setup_env();
    let path = "/api/services/bitping/drift/ignore?worker_id=7";

    // Anonymous -> 401
    let (status, _) = send(&env.app, Method::POST, path, None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Non-owner roles -> 403 (3.x Depends(_require_owner))
    for (bearer, cookie) in [
        (Some(env.reader_key.as_str()), None),
        (Some(env.fleet_key.as_str()), None),
        (None, Some(env.viewer_cookie.as_str())),
        (None, Some(env.writer_cookie.as_str())),
    ] {
        let (status, _) = send(&env.app, Method::POST, path, bearer, cookie).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    // Missing worker_id -> 422
    let (status, _) = send(
        &env.app,
        Method::POST,
        "/api/services/bitping/drift/ignore",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Non-integer worker_id -> 422
    let (status, _) = send(
        &env.app,
        Method::POST,
        "/api/services/bitping/drift/ignore?worker_id=notanint",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // Unknown slug -> 404 with 3.x en.json detail
    let (status, body) = send(
        &env.app,
        Method::POST,
        "/api/services/no-such-slug/drift/ignore?worker_id=7",
        Some(&env.admin_key),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        json!({ "detail": "Service 'no-such-slug' not found" })
    );
}
