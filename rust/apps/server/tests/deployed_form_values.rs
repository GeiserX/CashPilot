//! Tests for saved deploy-form values:
//! 1) Untouched rescale keeps saved settings across copies; a fresh server does not inherit them.
//! 2) GET /api/services/{slug} returns saved non-secret values for signed-in owners only,
//!    never leaks secrets / per_device IDs / URL userinfo / custom-service secrets, and omits
//!    empty maps so companion_gate parity is preserved.
//! 3) Scaling without a saved spec still succeeds when credentials are supplied.

mod common;

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, State},
    http::{Method, StatusCode},
    response::IntoResponse,
    routing::get,
};
use common::{ALL_WORKER_FEATURES, insert_worker, local_ip, req, runtime_secret, setup_server};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

#[derive(Default)]
struct RecordingWorker {
    deploys: Vec<(String, Value)>,
}

async fn spawn_recording_worker(state: Arc<Mutex<RecordingWorker>>) -> String {
    let app = Router::new()
        .route(
            "/api/containers/{slug}/deploy-checked",
            get(|Path(slug): Path<String>| async move {
                (
                    StatusCode::OK,
                    Json(json!({
                        "slug": slug,
                        "expected_container": "none",
                        "exists": false,
                    })),
                )
                    .into_response()
            })
            .post(
                |State(st): State<Arc<Mutex<RecordingWorker>>>,
                 Path(slug): Path<String>,
                 Json(body): Json<Value>| async move {
                    st.lock().unwrap().deploys.push((slug, body));
                    (
                        StatusCode::OK,
                        Json(json!({
                            "status": "deployed",
                            "container_id": "deadbeef1234",
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(state);
    let listener = TcpListener::bind((local_ip(), 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

fn add_capable_worker(
    store: &cashpilot_store_server::ServerStore,
    client_id: &str,
    name: &str,
    url: &str,
    wk: &str,
) -> i64 {
    let wid = insert_worker(store, client_id, name, url, "online", Some(wk), "[]");
    let sys = format!(r#"{{"features":{ALL_WORKER_FEATURES}}}"#);
    store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET system_info = ?1 WHERE id = ?2",
            rusqlite::params![sys, wid],
        )
        .unwrap();
    });
    wid
}

fn valid_xmr_wallet() -> String {
    format!("4{}", "A".repeat(94))
}

async fn post_deploy(
    app: &Router,
    cookie: &str,
    slug: &str,
    wid: i64,
    body: Value,
) -> (StatusCode, String) {
    let resp = app
        .clone()
        .oneshot(req(
            Method::POST,
            &format!("/api/deploy/{slug}?worker_id={wid}"),
            cookie,
            Some(body),
        ))
        .await
        .unwrap();
    let status = resp.status();
    let text = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    (status, text)
}

#[tokio::test]
async fn step1_untouched_rescale_keeps_saved_values_and_new_server_does_not_inherit() {
    let env = setup_server();
    let wk1 = runtime_secret("wk1", 401);
    let wk2 = runtime_secret("wk2", 402);
    let st1 = Arc::new(Mutex::new(RecordingWorker::default()));
    let st2 = Arc::new(Mutex::new(RecordingWorker::default()));
    let url1 = spawn_recording_worker(st1.clone()).await;
    let url2 = spawn_recording_worker(st2.clone()).await;
    let wid1 = add_capable_worker(&env.store, "w-form-1", "box-one", &url1, &wk1);
    let wid2 = add_capable_worker(&env.store, "w-form-2", "box-two", &url2, &wk2);

    let wallet = valid_xmr_wallet();
    let (status, txt) = post_deploy(
        &env.app,
        &env.owner_cookie,
        "xmrig",
        wid1,
        json!({
            "env": {
                "WALLET": wallet,
                "POOL_URL": "stratum+tcp://custom.pool:3333",
                "WORKER_NAME": "rig-one",
                "CPU_PERCENT": "25",
                "RANDOMX_MODE": "light"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "xmrig w1 initial failed: {txt}");
    st1.lock().unwrap().deploys.clear();

    // Untouched rescale (1 -> 2) with empty env preserves every saved setting on both copies.
    let (status, txt) = post_deploy(
        &env.app,
        &env.owner_cookie,
        "xmrig",
        wid1,
        json!({
            "instances": 2,
            "replace_existing": true,
            "env": {
                "WALLET": "",
                "POOL_URL": "",
                "WORKER_NAME": "",
                "CPU_PERCENT": "",
                "RANDOMX_MODE": ""
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "xmrig w1 rescale failed: {txt}");
    let copies: Vec<Value> = st1
        .lock()
        .unwrap()
        .deploys
        .iter()
        .filter(|(s, _)| s == "xmrig")
        .map(|(_, b)| b.clone())
        .collect();
    assert_eq!(copies.len(), 2);
    for (idx, spec) in copies.iter().enumerate() {
        assert_eq!(spec["env"]["CPU_PERCENT"], "25", "copy {}", idx + 1);
        assert_eq!(
            spec["env"]["POOL_URL"],
            "stratum+tcp://custom.pool:3333",
            "copy {}",
            idx + 1
        );
        assert_eq!(spec["env"]["RANDOMX_MODE"], "light", "copy {}", idx + 1);
        assert_eq!(spec["env"]["WALLET"], wallet, "copy {}", idx + 1);
        assert_eq!(spec["env"]["WORKER_NAME"], "rig-one", "copy {}", idx + 1);
        assert!(
            spec["command"]
                .as_str()
                .unwrap()
                .contains("--cpu-max-threads-hint=25")
        );
    }

    // Fresh server (wid2) does not inherit wid1's saved values: required fields fail with 400.
    let (status, _) = post_deploy(
        &env.app,
        &env.owner_cookie,
        "xmrig",
        wid2,
        json!({
            "env": {
                "WALLET": "",
                "POOL_URL": "",
                "WORKER_NAME": "",
                "CPU_PERCENT": "",
                "RANDOMX_MODE": ""
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(st2.lock().unwrap().deploys.is_empty());
}

#[tokio::test]
async fn step2_service_detail_returns_saved_env_without_leaking_secrets() {
    let env = setup_server();
    let wk1 = runtime_secret("wk1", 411);
    let wk2 = runtime_secret("wk2", 412);
    let st1 = Arc::new(Mutex::new(RecordingWorker::default()));
    let st2 = Arc::new(Mutex::new(RecordingWorker::default()));
    let url1 = spawn_recording_worker(st1).await;
    let url2 = spawn_recording_worker(st2).await;
    let wid1 = add_capable_worker(&env.store, "w-det-1", "box-one", &url1, &wk1);
    let wid2 = add_capable_worker(&env.store, "w-det-2", "box-two", &url2, &wk2);

    let wallet = valid_xmr_wallet();
    let hg_secret = runtime_secret("never-leak-pw", 711);

    for (wid, cpu, name) in [(wid1, "25", "rig-one"), (wid2, "75", "rig-two")] {
        let (status, txt) = post_deploy(
            &env.app,
            &env.owner_cookie,
            "xmrig",
            wid,
            json!({
                "env": {
                    "WALLET": wallet,
                    "POOL_URL": "stratum+tcp://custom.pool:3333",
                    "WORKER_NAME": name,
                    "CPU_PERCENT": cpu,
                    "RANDOMX_MODE": "light"
                }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "xmrig deploy failed: {txt}");
    }

    let earnapp_uuid = "sdk-node-deadbeef0123456789abcdef01234567";
    let (status, txt) = post_deploy(
        &env.app,
        &env.owner_cookie,
        "honeygain",
        wid1,
        json!({
            "env": {
                "HONEYGAIN_EMAIL": "ops@example.test",
                "HONEYGAIN_PASSWORD": hg_secret,
                "HONEYGAIN_DEVICE_NAME": "custom-hg-rig"
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "honeygain deploy failed: {txt}");

    let (status, txt) = post_deploy(
        &env.app,
        &env.owner_cookie,
        "earnapp",
        wid1,
        json!({ "env": { "EARNAPP_UUID": earnapp_uuid } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "earnapp deploy failed: {txt}");

    let custom_secret = runtime_secret("custom-sec", 799);
    let custom_def = json!({
        "name": "Secret Check",
        "image": "busybox:1.37.0",
        "command": "echo ok",
        "mem_limit": "256m",
        "data_path": "",
        "env": [
            {"key": "API_TOKEN", "value": custom_secret, "secret": true},
            {"key": "MODE", "value": "test", "secret": false}
        ]
    });
    let enc_custom = env
        .store
        .fernet()
        .encrypt_value(&custom_def.to_string())
        .unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO custom_services (slug, definition_encrypted) VALUES ('custom-secret-check', ?1)",
            rusqlite::params![enc_custom],
        )
        .unwrap();
    });

    let url_pass = runtime_secret("url-pw", 798);
    let url_tok = runtime_secret("url-tok", 797);
    let url_spec = json!({
        "image": "mysteriumnetwork/myst:latest",
        "env": {
            "UI_ADDRESS": format!("https://alice:{url_pass}@proxy.example.test:8443/path"),
            "UDP_PORTS": format!("https://{url_tok}@proxy.example.test:8443")
        }
    });
    let enc_url_spec = env
        .store
        .fernet()
        .encrypt_value(&url_spec.to_string())
        .unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES ('mysterium', ?1, ?2)",
            rusqlite::params![wid1, enc_url_spec],
        )
        .unwrap();
        // A server that was deleted left this one.
        conn.execute(
            "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) \
             SELECT slug, 9999, spec_encrypted FROM deployment_specs WHERE slug='xmrig' LIMIT 1",
            [],
        )
        .unwrap();
    });

    // Undeployed service omits saved_env and saved_secrets completely.
    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/traffmonetizer",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let undeployed: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert!(undeployed.get("saved_env").is_none());
    assert!(undeployed.get("saved_secrets").is_none());

    // Owner gets per-worker non-secret values for xmrig.
    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/xmrig",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let xmrig: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(xmrig["saved_env"].as_object().unwrap().len(), 2);
    assert_eq!(xmrig["saved_env"][wid1.to_string()]["CPU_PERCENT"], "25");
    assert_eq!(xmrig["saved_env"][wid2.to_string()]["CPU_PERCENT"], "75");
    assert_eq!(xmrig["saved_env"][wid1.to_string()]["WALLET"], wallet);

    // Honeygain: secret key name only, never password value (env or command).
    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/honeygain",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!raw.contains(&hg_secret));
    let hg: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        hg["saved_env"][wid1.to_string()]["HONEYGAIN_EMAIL"],
        "ops@example.test"
    );
    assert!(
        hg["saved_env"][wid1.to_string()]
            .get("HONEYGAIN_PASSWORD")
            .is_none()
    );
    assert_eq!(
        hg["saved_secrets"][wid1.to_string()],
        json!(["HONEYGAIN_PASSWORD"])
    );

    // per_device key (earnapp EARNAPP_UUID): key name only, never value.
    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/earnapp",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!raw.contains(earnapp_uuid));
    let ea: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        ea["saved_secrets"][wid1.to_string()],
        json!(["EARNAPP_UUID"])
    );

    // URL userinfo (both user:pass@ and token@) never appears in saved_env.
    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/mysterium",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!raw.contains(&url_pass));
    assert!(!raw.contains(&url_tok));
    let myst: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        myst["saved_secrets"][wid1.to_string()],
        json!(["UI_ADDRESS", "UDP_PORTS"])
    );

    // Custom service never leaks its secret env var and omits saved_env/saved_secrets.
    let resp = env
        .app
        .clone()
        .oneshot(req(
            Method::GET,
            "/api/services/custom-secret-check",
            &env.owner_cookie,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!raw.contains(&custom_secret));
    let custom_val: Value = serde_json::from_str(&raw).unwrap();
    assert!(custom_val.get("saved_env").is_none());
    assert!(custom_val.get("saved_secrets").is_none());

    // Bearer API key and non-owner sessions receive neither saved_env nor saved_secrets.
    let bearer_req = axum::http::Request::builder()
        .method(Method::GET)
        .uri("/api/services/honeygain")
        .header(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", runtime_secret("adm", 2)),
        )
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = env.app.clone().oneshot(bearer_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert!(body.get("saved_env").is_none());
    assert!(body.get("saved_secrets").is_none());

    for cookie in [&env.viewer_cookie, &env.writer_cookie] {
        let resp = env
            .app
            .clone()
            .oneshot(req(Method::GET, "/api/services/honeygain", cookie, None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert!(body.get("saved_env").is_none());
        assert!(body.get("saved_secrets").is_none());
    }
}

#[tokio::test]
async fn step3_scale_without_saved_spec() {
    let env = setup_server();
    let wk1 = runtime_secret("wk1", 421);
    let st1 = Arc::new(Mutex::new(RecordingWorker::default()));
    let url1 = spawn_recording_worker(st1.clone()).await;
    let wid1 = add_capable_worker(&env.store, "w-scale-1", "box-scale", &url1, &wk1);

    let tok = format!("33333|{}", runtime_secret("tm-nospec", 723));
    let (status, txt) = post_deploy(
        &env.app,
        &env.owner_cookie,
        "traffmonetizer",
        wid1,
        json!({
            "instances": 2,
            "replace_existing": true,
            "env": {
                "TRAFFMONETIZER_TOKEN": tok,
                "TRAFFMONETIZER_DEVICE_NAME": "nospec-box",
                "HOME": "/var/lib/tm"
            }
        }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "scale without saved spec failed: {txt}"
    );
    let copies: Vec<Value> = st1
        .lock()
        .unwrap()
        .deploys
        .iter()
        .filter(|(s, _)| s == "traffmonetizer")
        .map(|(_, b)| b.clone())
        .collect();
    assert_eq!(copies.len(), 2);
    assert_eq!(copies[0]["env"]["TRAFFMONETIZER_TOKEN"], tok);
    assert_eq!(copies[1]["env"]["TRAFFMONETIZER_TOKEN"], tok);
    assert_eq!(copies[0]["env"]["TRAFFMONETIZER_DEVICE_NAME"], "nospec-box");
    assert_eq!(
        copies[1]["env"]["TRAFFMONETIZER_DEVICE_NAME"],
        "nospec-box-2"
    );
}
