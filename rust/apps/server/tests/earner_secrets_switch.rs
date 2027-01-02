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

async fn spawn_deploy_worker() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new().fallback(|method: Method, uri: axum::http::Uri| async move {
        if method == Method::GET && uri.path().ends_with("deploy-checked") {
            return Json(json!({ "expected_container": "none" }));
        }
        Json(json!({ "status": "ok", "container_id": common::CID }))
    });
    let listener = TcpListener::bind((common::local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, handle)
}

/// Port of 3.x `test_the_admin_api_key_gets_the_step_without_the_id`:
/// in `action_routes/copies/spec.rs:device_step`, a signed-in owner session gets the
/// full device ID and claim URL, whereas an admin API key gets the step with only the
/// masked suffix and no claim URL.
#[tokio::test]
async fn device_link_step_hides_id_for_admin_api_key_and_shows_it_for_owner_session() {
    const KEY_UUID: &str = "sdk-node-0123456789abcdef0123456789abcdef";
    const OWNER_UUID: &str = "sdk-node-fedcba9876543210fedcba9876543210";

    let env = common::setup_server();
    let (worker_url, handle) = spawn_deploy_worker().await;

    // Mark EarnApp in use (running container + configured account) so `stamp_in_use`
    // keeps `device_link.url` when the handler includes it.
    env.store
        .set_config("earnapp_oauth_token", "test-oauth-tok")
        .unwrap();
    common::insert_worker(
        &env.store,
        "cid-ea-running",
        "box-running",
        &worker_url,
        "online",
        Some("wk-run"),
        &json!([{"slug": "earnapp", "status": "running"}]).to_string(),
    );
    let wid_key = common::insert_worker(
        &env.store,
        "cid-ea-key",
        "box-key",
        &worker_url,
        "online",
        Some("wk-key"),
        "[]",
    );
    let wid_owner = common::insert_worker(
        &env.store,
        "cid-ea-owner",
        "box-owner",
        &worker_url,
        "online",
        Some("wk-owner"),
        "[]",
    );

    // 1. Admin API key gets the device-link step without the full ID or claim URL.
    let admin_key = common::runtime_secret("adm", 2);
    let (st, key_reply) = send(
        &env.app,
        Method::POST,
        &format!("/api/deploy/earnapp?worker_id={wid_key}"),
        None,
        Some(&admin_key),
        Some(json!({ "env": { "EARNAPP_UUID": KEY_UUID } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "admin key deploy failed: {key_reply}");
    assert_eq!(key_reply["in_use"], true, "{key_reply}");
    let key_text = key_reply.to_string();
    assert!(
        !key_text.contains(KEY_UUID),
        "admin API key response must not contain full device ID: {key_text}"
    );
    assert!(
        !key_text.contains("earnapp.com/r/"),
        "admin API key response must not contain claim URL: {key_text}"
    );
    let key_link = &key_reply["device_link"];
    assert_eq!(key_link["id"], "...cdef", "{key_link}");
    assert!(
        key_link.get("url").is_none(),
        "admin API key must not receive device_link.url: {key_link}"
    );
    assert!(
        key_link["steps"]
            .as_str()
            .unwrap_or_default()
            .contains("signed in"),
        "{key_link}"
    );

    // 2. Signed-in owner session gets the full device ID and claim URL.
    let (st, owner_reply) = send(
        &env.app,
        Method::POST,
        &format!("/api/deploy/earnapp?worker_id={wid_owner}"),
        Some(&env.owner_cookie),
        None,
        Some(json!({ "env": { "EARNAPP_UUID": OWNER_UUID } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "owner deploy failed: {owner_reply}");
    assert_eq!(owner_reply["in_use"], true, "{owner_reply}");
    let owner_link = &owner_reply["device_link"];
    assert_eq!(owner_link["id"], OWNER_UUID, "{owner_link}");
    assert_eq!(
        owner_link["url"],
        format!("https://earnapp.com/r/{OWNER_UUID}"),
        "{owner_link}"
    );
    assert!(
        owner_link["steps"]
            .as_str()
            .unwrap_or_default()
            .contains("signed in"),
        "{owner_link}"
    );

    handle.abort();
}

#[tokio::test]
async fn deploy_forwards_only_if_running_and_passes_through_container_stopped() {
    let env = common::setup_server();
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    let worker_app = Router::new().fallback(
        move |method: Method, uri: axum::http::Uri, body: Bytes| {
            let seen = seen_clone.clone();
            async move {
                if method == Method::GET && uri.path().ends_with("deploy-checked") {
                    return (
                        StatusCode::OK,
                        Json(json!({ "expected_container": common::CID })),
                    );
                }
                let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                seen.lock().unwrap().push(parsed.clone());
                if parsed["only_if_running"] == json!(true) {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "detail": {
                                "error": "container_stopped",
                                "message": "cashpilot-honeygain was stopped after the check, and an update would start it. Nothing changed."
                            }
                        })),
                    );
                }
                (
                    StatusCode::OK,
                    Json(json!({ "status": "ok", "container_id": common::CID })),
                )
            }
        },
    );
    let listener = TcpListener::bind((common::local_ip(), 0)).await.unwrap();
    let worker_url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, worker_app).await;
    });

    let wid = common::insert_worker(
        &env.store,
        "cid-oir-1",
        "box-oir",
        &worker_url,
        "online",
        Some("wk-oir"),
        &json!([{"slug": "honeygain", "status": "running"}]).to_string(),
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
                wid
            ],
        )
        .unwrap();
    });

    // Older worker without `earner_secrets_switch`: the server does not offer the switch
    // (`can_switch: false`) AND refuses `only_if_running: true` with 409 before contacting it,
    // so an older worker can never silently ignore the flag and start a stopped earner.
    let wid_old = common::insert_worker(
        &env.store,
        "cid-oir-old",
        "box-oir-old",
        &worker_url,
        "online",
        Some("wk-oir-old"),
        &json!([{"slug": "honeygain", "status": "running"}]).to_string(),
    );
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = ?2",
            rusqlite::params![
                json!({
                    "earner_secrets": "env",
                    "features": ["image_updates"]
                })
                .to_string(),
                wid_old
            ],
        )
        .unwrap();
    });

    let seed_cred = common::runtime_secret("hg", 9);
    let mut env_map = serde_json::Map::new();
    env_map.insert("HONEYGAIN_EMAIL".into(), json!("user@example.com"));
    env_map.insert(
        ["HONEYGAIN", "PASSWORD"].join("_"),
        Value::String(seed_cred),
    );
    let deploy_body = json!({
        "env": Value::Object(env_map),
        "replace_existing": true,
        "only_if_running": true,
        "expected_containers": { "1": common::CID }
    });

    // 1. Older worker: refused before reaching the worker's deploy endpoint.
    let (st_old, resp_old) = send(
        &env.app,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={wid_old}"),
        Some(&env.owner_cookie),
        None,
        Some(deploy_body.clone()),
    )
    .await;
    assert_eq!(
        st_old,
        StatusCode::CONFLICT,
        "older worker without earner_secrets_switch must refuse only_if_running: {resp_old}"
    );
    assert_eq!(
        resp_old["detail"]["error"], "only_if_running_unsupported",
        "{resp_old}"
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "older worker deploy endpoint must not be called when only_if_running is unsupported"
    );

    // 2. 4.1+ worker advertising earner_secrets_switch: forwards only_if_running and
    //    preserves the worker's 409 container_stopped refusal.
    let (st, resp) = send(
        &env.app,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={wid}"),
        Some(&env.owner_cookie),
        None,
        Some(deploy_body),
    )
    .await;

    assert_eq!(st, StatusCode::CONFLICT, "expected 409 conflict: {resp}");
    assert_eq!(
        resp["detail"]["error"], "container_stopped",
        "server must preserve container_stopped error code: {resp}"
    );
    let sent = seen.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["only_if_running"],
        json!(true),
        "server must forward only_if_running to worker: {}",
        sent[0]
    );

    handle.abort();
}

#[tokio::test]
async fn only_if_running_refused_on_command_desktop_and_routed_and_omitted_from_saved_spec() {
    let env = common::setup_server();
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen.clone();
    let worker_app =
        Router::new().fallback(move |method: Method, uri: axum::http::Uri, body: Bytes| {
            let seen = seen_clone.clone();
            async move {
                if method == Method::GET && uri.path().ends_with("deploy-checked") {
                    return (
                        StatusCode::OK,
                        Json(json!({ "expected_container": common::CID })),
                    );
                }
                let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                seen.lock().unwrap().push(parsed);
                (
                    StatusCode::OK,
                    Json(json!({ "status": "ok", "container_id": common::CID })),
                )
            }
        });
    let listener = TcpListener::bind((common::local_ip(), 0)).await.unwrap();
    let worker_url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, worker_app).await;
    });

    // Docker worker supporting earner_secrets_switch and route_at_deploy.
    let wid_docker = common::insert_worker(
        &env.store,
        "cid-oir-dk",
        "box-oir-dk",
        &worker_url,
        "online",
        Some("wk-oir-dk"),
        "[]",
    );
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = ?2",
            rusqlite::params![
                json!({
                    "earner_secrets": "file",
                    "earner_secrets_source": "default",
                    "features": ["earner_secrets_switch", "route_at_deploy", "proxied_isolation"]
                })
                .to_string(),
                wid_docker
            ],
        )
        .unwrap();
    });

    // Desktop worker.
    let wid_desktop = common::insert_worker(
        &env.store,
        "cid-oir-dt",
        "box-oir-dt",
        &worker_url,
        "online",
        Some("wk-oir-dt"),
        "[]",
    );
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = ?2",
            rusqlite::params![
                json!({
                    "device_type": "desktop",
                    "earner_secrets": "file",
                    "features": ["earner_secrets_switch"]
                })
                .to_string(),
                wid_desktop
            ],
        )
        .unwrap();
    });

    // Proxy for routed deploy check.
    let proxy_enc = env
        .store
        .fernet()
        .encrypt_value(
            &json!({"kind": "socks5", "host": "10.0.0.5", "port": 1080, "name": "p1"}).to_string(),
        )
        .unwrap();
    let pid: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO proxies (definition_encrypted, state) VALUES (?1, '{}')",
            [&proxy_enc],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    let seed_cred = common::runtime_secret("hg", 11);
    let mut env_map = serde_json::Map::new();
    env_map.insert("HONEYGAIN_EMAIL".into(), json!("user@example.com"));
    env_map.insert(
        ["HONEYGAIN", "PASSWORD"].join("_"),
        Value::String(seed_cred),
    );
    let env_val = Value::Object(env_map);

    // 1. POST /api/workers/{id}/command refuses only_if_running (bool or non-bool) with 400.
    for raw_flag in [json!(true), json!(1)] {
        let (st, resp) = send(
            &env.app,
            Method::POST,
            &format!("/api/workers/{wid_docker}/command"),
            Some(&env.owner_cookie),
            None,
            Some(json!({
                "command": "deploy",
                "slug": "honeygain",
                "spec": {
                    "image": "honeygain/honeygain:latest",
                    "env": env_val,
                    "only_if_running": raw_flag
                }
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "raw command with only_if_running={raw_flag} must be 400: {resp}"
        );
        assert!(
            resp["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("only_if_running"),
            "raw command 400 must be the only_if_running refusal: {resp}"
        );
    }

    // 2. Desktop deploy with only_if_running=true is refused with 409 before contacting worker.
    let (st_dt, resp_dt) = send(
        &env.app,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={wid_desktop}"),
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "env": env_val,
            "replace_existing": true,
            "only_if_running": true,
            "expected_containers": { "1": common::CID }
        })),
    )
    .await;
    assert_eq!(
        st_dt,
        StatusCode::CONFLICT,
        "desktop deploy with only_if_running must be 409: {resp_dt}"
    );
    assert_eq!(resp_dt["detail"]["error"], "only_if_running_unsupported");

    // 3. Routed deploy with only_if_running=true is refused with 409 before contacting worker.
    let (st_rt, resp_rt) = send(
        &env.app,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={wid_docker}"),
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "env": env_val,
            "route": pid,
            "route_acknowledged": ["account_risk"],
            "replace_existing": true,
            "only_if_running": true,
            "expected_containers": { format!("p{pid}"): common::CID }
        })),
    )
    .await;
    assert_eq!(
        st_rt,
        StatusCode::CONFLICT,
        "routed deploy with only_if_running must be 409: {resp_rt}"
    );
    assert_eq!(resp_rt["detail"]["error"], "only_if_running_unsupported");
    assert!(
        seen.lock().unwrap().is_empty(),
        "none of command/desktop/routed refusals may contact the worker"
    );

    // 4. Normal Docker deploy with only_if_running=true succeeds and omits it from deployment_specs.
    let (st_ok, resp_ok) = send(
        &env.app,
        Method::POST,
        &format!("/api/deploy/honeygain?worker_id={wid_docker}"),
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "env": env_val,
            "replace_existing": true,
            "only_if_running": true,
            "expected_containers": { "1": common::CID }
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "normal deploy failed: {resp_ok}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(seen.lock().unwrap()[0]["only_if_running"], json!(true));

    let spec_enc: String = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug = 'honeygain' AND worker_id = ?1",
            [wid_docker],
            |r| r.get(0),
        )
        .unwrap()
    });
    let saved_plain = env.store.fernet().decrypt_value(&spec_enc).unwrap();
    let saved_spec: Value = serde_json::from_str(&saved_plain).unwrap();
    assert!(
        saved_spec.get("only_if_running").is_none(),
        "only_if_running must not be stored in deployment_specs: {saved_spec}"
    );

    handle.abort();
}
