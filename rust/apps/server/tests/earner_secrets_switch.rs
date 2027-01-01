//! Server integration tests for earner-secrets default/switch endpoints:
//! - `POST /api/workers/{worker_id}/earner-secrets` allows the owner or an admin
//!   API key (refusing viewer, writer, reader, fleet key, and anonymous callers)
//!   and proxies `{"enable": true}` to the worker's `POST /api/earner-secrets`.
//! - `GET /api/settings/earner-secrets` exposes `source` and `can_switch`, and
//!   counts `in_config` using `shape.secrets_in_config` (falling back to `env_keys`
//!   for older workers).

mod common;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    http::{Method, Request, StatusCode, header},
    routing::post,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(header::HOST, "localhost:8080");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
        if !matches!(method, Method::GET | Method::HEAD) {
            b = b.header(header::ORIGIN, "http://localhost:8080");
        }
    }
    if let Some(tok) = bearer {
        b = b.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req_body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(b.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

async fn spawn_earner_secrets_worker() -> (
    String,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<Value>>>,
    tokio::task::JoinHandle<()>,
) {
    let hits = Arc::new(AtomicUsize::new(0));
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let h = hits.clone();
    let b = bodies.clone();
    let app = Router::new().route(
        "/api/earner-secrets",
        post(move |body: Bytes| {
            let h = h.clone();
            let b = b.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                b.lock().unwrap().push(parsed);
                (
                    StatusCode::OK,
                    Json(json!({
                        "mode": "file",
                        "source": "default",
                        "in_config": ["honeygain"],
                        "in_config_stopped": [],
                        "in_config_copies": []
                    })),
                )
            }
        }),
    );
    let listener = TcpListener::bind((common::local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, hits, bodies, handle)
}

#[tokio::test]
async fn switch_route_is_owner_only_and_proxies_enable_true() {
    let env = common::setup_server();
    let (worker_url, hits, bodies, handle) = spawn_earner_secrets_worker().await;
    let wid = common::insert_worker(
        &env.store,
        "cid-switch-1",
        "box-switch",
        &worker_url,
        "online",
        Some("worker-own-key-1"),
        "[]",
    );
    let path = format!("/api/workers/{wid}/earner-secrets");
    let reader_key = common::runtime_secret("ro", 1);

    // Anonymous -> 401.
    let (st, _) = send(&env.app, Method::POST, &path, None, None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Viewer -> 403.
    let (st, _) = send(
        &env.app,
        Method::POST,
        &path,
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Writer -> 403.
    let (st, _) = send(
        &env.app,
        Method::POST,
        &path,
        Some(&env.writer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Read-only bearer token -> 403.
    let (st, _) = send(&env.app, Method::POST, &path, None, Some(&reader_key), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Fleet key -> 403.
    let (st, _) = send(
        &env.app,
        Method::POST,
        &path,
        None,
        Some(&env.fleet_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "unauthorized callers must never reach the worker"
    );

    // Owner session -> 200 and proxies {"enable": true} to the worker.
    let (st, resp) = send(
        &env.app,
        Method::POST,
        &path,
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "owner switch failed: {resp}");
    assert_eq!(resp["mode"], "file");
    assert_eq!(resp["source"], "default");
    assert_eq!(resp["in_config"], json!(["honeygain"]));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        bodies.lock().unwrap().as_slice(),
        &[json!({"enable": true})]
    );

    // Admin API key -> 200 and proxies {"enable": true} to the worker (same as /isolation).
    let admin_key = common::runtime_secret("adm", 2);
    let (st, resp) = send(&env.app, Method::POST, &path, None, Some(&admin_key), None).await;
    assert_eq!(st, StatusCode::OK, "admin API key switch failed: {resp}");
    assert_eq!(resp["mode"], "file");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        bodies.lock().unwrap().as_slice(),
        &[json!({"enable": true}), json!({"enable": true})]
    );

    handle.abort();
}

#[tokio::test]
async fn settings_earner_secrets_reports_source_can_switch_and_counts_only_real_secrets() {
    let env = common::setup_server();

    // 1. New worker reporting secrets_in_config: ProxyRack with blank optional API_KEY
    //    (secrets_in_config: false) must NOT be counted as exposed, while Honeygain
    //    (secrets_in_config: true) IS counted.
    let wid_new = common::insert_worker(
        &env.store,
        "cid-es-new",
        "box-a",
        "http://127.0.0.1:8081",
        "online",
        Some("k1"),
        &json!([
            {
                "slug": "proxyrack",
                "shape": {
                    "secrets_file": false,
                    "secrets_in_config": false,
                    "env_keys": ["UUID", "API_KEY"]
                }
            },
            {
                "slug": "honeygain",
                "shape": {
                    "secrets_file": false,
                    "secrets_in_config": true,
                    "env_keys": ["HONEYGAIN_EMAIL", "HONEYGAIN_PASSWORD"]
                }
            },
            {
                "slug": "earnfm",
                "shape": {
                    "secrets_file": true,
                    "secrets_in_config": false,
                    "env_keys": ["EARNFM_TOKEN"]
                }
            }
        ])
        .to_string(),
    );
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = ?2",
            rusqlite::params![
                json!({
                    "earner_secrets": "env",
                    "earner_secrets_source": "default",
                    "features": ["earner_secrets_switch"]
                })
                .to_string(),
                wid_new
            ],
        )
        .unwrap();
    });

    // 2. Older worker without `secrets_in_config` or `earner_secrets_switch`:
    //    falls back to checking `env_keys` against the catalog's secret keys.
    let wid_old = common::insert_worker(
        &env.store,
        "cid-es-old",
        "box-b",
        "http://127.0.0.1:8082",
        "online",
        Some("k2"),
        &json!([
            {
                "slug": "proxyrack",
                "shape": {
                    "secrets_file": false,
                    "env_keys": ["UUID"]
                }
            },
            {
                "slug": "honeygain",
                "shape": {
                    "secrets_file": false,
                    "env_keys": ["HONEYGAIN_EMAIL", "HONEYGAIN_PASSWORD"]
                }
            }
        ])
        .to_string(),
    );
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = ?2",
            rusqlite::params![
                json!({
                    "earner_secrets": "env",
                    "earner_secrets_source": "setting",
                    "features": []
                })
                .to_string(),
                wid_old
            ],
        )
        .unwrap();
    });

    // 3. Desktop worker with earner_secrets_switch in features must still report can_switch=false.
    let wid_desk = common::insert_worker(
        &env.store,
        "cid-es-desk",
        "box-c",
        "http://127.0.0.1:8083",
        "online",
        Some("k3"),
        "[]",
    );
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = ?2",
            rusqlite::params![
                json!({
                    "device_type": "desktop",
                    "earner_secrets": "file",
                    "earner_secrets_source": "default",
                    "features": ["earner_secrets_switch"]
                })
                .to_string(),
                wid_desk
            ],
        )
        .unwrap();
    });

    let (st, rows) = send(
        &env.app,
        Method::GET,
        "/api/settings/earner-secrets",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let list = rows.as_array().unwrap();
    assert_eq!(list.len(), 3);

    // box-a: new worker
    assert_eq!(list[0]["worker"], "box-a");
    assert_eq!(list[0]["mode"], "env");
    assert_eq!(list[0]["source"], "default");
    assert_eq!(list[0]["can_switch"], true);
    assert_eq!(list[0]["in_file"], 1);
    assert_eq!(list[0]["in_config"], 1);

    // box-b: older worker (ProxyRack without API_KEY in env_keys is not counted)
    assert_eq!(list[1]["worker"], "box-b");
    assert_eq!(list[1]["mode"], "env");
    assert_eq!(list[1]["source"], "setting");
    assert_eq!(list[1]["can_switch"], false);
    assert_eq!(list[1]["in_file"], 0);
    assert_eq!(list[1]["in_config"], 1);

    // box-c: desktop
    assert_eq!(list[2]["worker"], "box-c");
    assert_eq!(list[2]["kind"], "desktop");
    assert_eq!(list[2]["can_switch"], false);
}
