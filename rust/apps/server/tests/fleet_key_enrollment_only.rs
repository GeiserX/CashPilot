//! Server-side tests proving a worker accepts the shared fleet key for enrollment only:
//! outbound server calls use the worker's own key only.

mod common;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, Method, Request, StatusCode, header},
    routing::any,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const ADMIN_SEED: u32 = 2;

fn admin_key() -> String {
    common::runtime_secret("adm", ADMIN_SEED)
}

async fn spawn_recording_worker() -> (
    String,
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    let hits = Arc::new(AtomicUsize::new(0));
    let auths = Arc::new(Mutex::new(Vec::new()));
    let h = hits.clone();
    let a = auths.clone();
    let app = Router::new().fallback(any(move |headers: HeaderMap| {
        let h = h.clone();
        let a = a.clone();
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            let auth = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            a.lock().unwrap().push(auth);
            (StatusCode::OK, Json(json!({"status": "stopped"})))
        }
    }));
    let listener = TcpListener::bind((common::local_ip(), 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, hits, auths, handle)
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn server_refuses_unconfirmed_shared_key_worker_without_contacting_worker() {
    let env = common::setup_server();
    let admin = admin_key();
    let (worker_url, hits, _auths, handle) = spawn_recording_worker().await;

    let (st, hb) = send_json(
        &env.app,
        Method::POST,
        "/api/workers/heartbeat",
        &env.fleet_key,
        Some(json!({
            "name": "box-unconfirmed",
            "client_id": "11111111111111111111111111111111",
            "url": worker_url,
            "containers": [],
            "system_info": {"os": "Linux", "docker_available": true}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let worker_id = hb["worker_id"].as_i64().unwrap();
    assert!(hb["worker_key"].as_str().is_some_and(|s| !s.is_empty()));

    let (cmd_st, cmd_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(cmd_st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        cmd_body["detail"]
            .as_str()
            .is_some_and(|s| s.contains("not finished joining")),
        "expected api.worker_still_joining detail, got {cmd_body}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "server must not contact an unconfirmed worker"
    );

    handle.abort();
}

#[tokio::test]
async fn server_refuses_empty_client_id_row_without_contacting_worker() {
    let env = common::setup_server();
    let admin = admin_key();
    let (worker_url, hits, _auths, handle) = spawn_recording_worker().await;

    let worker_id: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, client_id, url, status, key_confirmed, containers, system_info, last_heartbeat) \
             VALUES ('legacy-empty', '', ?1, 'online', 0, '[]', '{}', datetime('now'))",
            rusqlite::params![&worker_url],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    let (cmd_st, cmd_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(cmd_st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        cmd_body["detail"]
            .as_str()
            .is_some_and(|s| s.contains("not finished joining")),
        "expected api.worker_still_joining detail, got {cmd_body}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "server must not contact a worker row with empty client_id"
    );

    handle.abort();
}

#[tokio::test]
async fn server_requires_readable_own_key_for_confirmed_worker() {
    let env = common::setup_server();
    let admin = admin_key();
    let (worker_url, hits, _auths, handle) = spawn_recording_worker().await;

    let cid = "22222222222222222222222222222222";
    let (st1, hb1) = send_json(
        &env.app,
        Method::POST,
        "/api/workers/heartbeat",
        &env.fleet_key,
        Some(json!({
            "name": "box-corrupt-key",
            "client_id": cid,
            "url": worker_url,
            "containers": [],
            "system_info": {"os": "Linux", "docker_available": true}
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::OK);
    let worker_id = hb1["worker_id"].as_i64().unwrap();
    let own_key = hb1["worker_key"].as_str().unwrap().to_owned();

    // Confirm the worker.
    let (st2, _) = send_json(
        &env.app,
        Method::POST,
        "/api/workers/heartbeat",
        &own_key,
        Some(json!({
            "name": "box-corrupt-key",
            "client_id": cid,
            "url": worker_url,
            "containers": [],
            "system_info": {"os": "Linux", "docker_available": true}
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);

    // Replace stored encrypted key with ciphertext from a different Fernet key.
    let other_enc = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .encrypt_value("fixture-key-under-other-fernet")
        .unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET api_key_enc = ?1 WHERE id = ?2",
            rusqlite::params![other_enc, worker_id],
        )
        .unwrap();
    });

    let (cmd_st, cmd_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(cmd_st, StatusCode::SERVICE_UNAVAILABLE);
    let detail = cmd_body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("can no longer read this worker's key")
            && detail.contains("11 minutes")
            && detail.contains("one-time token"),
        "expected api.worker_key_unreadable detail, got {cmd_body}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "server must require a readable worker key"
    );

    handle.abort();
}

#[tokio::test]
async fn server_requires_confirmed_own_key_for_token_enrolled_worker() {
    let env = common::setup_server();
    let admin = admin_key();
    let (worker_url, hits, _, handle) = spawn_recording_worker().await;

    let cid = "44444444444444444444444444444444";
    let worker_id: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers(client_id, name, url, status, api_key_enc, key_confirmed, \
             containers, system_info, last_heartbeat) \
             VALUES(?1, 'box-token', ?2, 'online', NULL, 0, '[]', '{}', datetime('now'))",
            rusqlite::params![cid, worker_url],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO enrollment_tokens(token_hash, name, created_at, expires_at, \
             used_at, client_id) \
             VALUES('tok-hash-s4', 'box-token', datetime('now'), datetime('now', '+1 hour'), \
             datetime('now'), ?1)",
            rusqlite::params![cid],
        )
        .unwrap();
        id
    });

    let (cmd_st, cmd_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(cmd_st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        cmd_body["detail"]
            .as_str()
            .is_some_and(|s| s.contains("This server has not finished joining your fleet")),
        "expected api.worker_still_joining detail, got {cmd_body}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    handle.abort();
}

#[tokio::test]
async fn server_requires_confirmed_own_key_for_desktop_worker() {
    let env = common::setup_server();
    let admin = admin_key();
    let (worker_url, hits, _, handle) = spawn_recording_worker().await;

    let cid = "55555555555555555555555555555555";
    let worker_id: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers(client_id, name, url, status, api_key_enc, key_confirmed, \
             containers, system_info, last_heartbeat) \
             VALUES(?1, 'desktop-box', ?2, 'online', NULL, 0, '[]', \
             '{\"device_type\":\"desktop\"}', datetime('now'))",
            rusqlite::params![cid, worker_url],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    let (cmd_st, cmd_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(cmd_st, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        cmd_body["detail"]
            .as_str()
            .is_some_and(|s| s.contains("This Desktop has not finished joining your fleet")),
        "expected api.desktop_has_not_finished_joining detail, got {cmd_body}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    handle.abort();
}

#[tokio::test]
async fn server_requires_readable_own_key_for_confirmed_desktop_worker() {
    let env = common::setup_server();
    let admin = admin_key();
    let (worker_url, hits, _, handle) = spawn_recording_worker().await;

    let cid = "66666666666666666666666666666666";
    let other_enc = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .encrypt_value("fixture-desktop-key-under-other-fernet")
        .unwrap();
    let worker_id: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers(client_id, name, url, status, api_key_enc, key_confirmed, \
             containers, system_info, last_heartbeat) \
             VALUES(?1, 'desktop-corrupt', ?2, 'online', ?3, 1, '[]', \
             '{\"device_type\":\"desktop\"}', datetime('now'))",
            rusqlite::params![cid, worker_url, other_enc],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    let (cmd_st, cmd_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(cmd_st, StatusCode::SERVICE_UNAVAILABLE);
    let detail = cmd_body["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("can no longer read this Desktop's key")
            && detail.contains("CashPilot Club Desktop")
            && !detail.contains("11 minutes"),
        "expected api.desktop_key_unreadable detail, got {cmd_body}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    handle.abort();
}

#[tokio::test]
async fn enrollment_token_probe_reports_unreadable_key_without_contacting_worker() {
    let env = common::setup_server();
    let admin = admin_key();
    let (worker_url, hits, _, handle) = spawn_recording_worker().await;

    let cid = "77777777777777777777777777777777";
    let other_enc = cashpilot_store_server::FernetKey::generate()
        .unwrap()
        .encrypt_value("fixture-probe-key-under-other-fernet")
        .unwrap();
    let token_id: i64 = env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers(client_id, name, url, status, api_key_enc, key_confirmed, \
             containers, system_info, last_heartbeat) \
             VALUES(?1, 'box-probe-corrupt', ?2, 'online', ?3, 1, '[]', '{}', datetime('now'))",
            rusqlite::params![cid, worker_url, other_enc],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO enrollment_tokens(token_hash, name, created_at, expires_at, \
             used_at, client_id) \
             VALUES('tok-hash-probe', 'box-probe-corrupt', datetime('now'), \
             datetime('now', '+1 hour'), datetime('now'), ?1)",
            rusqlite::params![cid],
        )
        .unwrap();
        conn.last_insert_rowid()
    });

    let (st, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/fleet/enrollment-tokens/{token_id}?probe=true"),
        &admin,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={body}");
    assert_eq!(body["worker"]["reachable"], json!(false));
    let err = body["worker"]["error"].as_str().unwrap_or_default();
    assert!(
        err.contains("can no longer read this worker's key")
            && !err.contains("not finished joining"),
        "expected api.worker_key_unreadable probe error, got {body}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    handle.abort();
}

/// One heartbeat of the worker `name`, and the text of the answer.
async fn beat(env: &common::TestEnv, name: &str, key: &str, lang: Option<&str>) -> (u16, String) {
    let mut request = Request::post("/api/workers/heartbeat")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(lang) = lang {
        request = request.header(header::ACCEPT_LANGUAGE, lang);
    }
    let body = json!({"name": name, "client_id": "44444444444444444444444444444444"});
    let request = request.body(Body::from(body.to_string())).unwrap();
    let answer = env.app.clone().oneshot(request).await.unwrap();
    let status = answer.status().as_u16();
    let body = axum::body::to_bytes(answer.into_body(), 65536)
        .await
        .unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

/// Enrolls the worker `name` and returns its own key, which it has not used yet.
async fn enroll(env: &common::TestEnv, name: &str) -> String {
    let (status, body) = beat(env, name, &env.fleet_key, None).await;
    assert_eq!(status, 200, "{body}");
    let reply: Value = serde_json::from_str(&body).unwrap();
    reply["worker_key"].as_str().unwrap().to_owned()
}

/// The worker got its key 25 hours ago and has never used it.
fn never_completed(env: &common::TestEnv) {
    let changed = env.store.with_connection(|conn| {
        conn.execute(
            "UPDATE workers SET key_confirmed = 0, key_issued_at = datetime('now', '-25 hours')",
            [],
        )
        .unwrap()
    });
    assert_eq!(changed, 1);
}

/// CashPilotClub Desktop reads the English texts, so each word counts
/// (`desktop-fleet/src/protocol.rs`). A caller that asks for another language gets that one.
#[tokio::test]
async fn a_worker_that_is_known_hears_why_the_shared_key_is_refused() {
    let env = common::setup_server();
    let own = enroll(&env, "box-known").await;
    let detail = |body: &str| {
        let body: Value = serde_json::from_str(body).unwrap();
        body["detail"].as_str().unwrap().to_owned()
    };

    never_completed(&env);
    let (status, body) = beat(&env, "box-known", &env.fleet_key, None).await;
    assert_eq!(status, 401);
    assert!(!body.contains(&own));
    assert_eq!(
        detail(&body),
        "Enrollment was never completed for this worker and the shared key is no longer accepted \
         for it. Upgrade the worker to 1.0.0+ with a writable, persistent /data, then remove it in \
         the fleet page so it can enroll again."
    );
    let (status, body) = beat(&env, "box-known", &env.fleet_key, Some("de")).await;
    assert_eq!(status, 401);
    assert!(
        detail(&body).starts_with("Die Aufnahme dieses Workers wurde nie abgeschlossen"),
        "{body}"
    );

    assert_eq!(beat(&env, "box-known", &own, None).await.0, 200);
    let (status, body) = beat(&env, "box-known", &env.fleet_key, None).await;
    assert_eq!(status, 401);
    assert!(!body.contains(&own));
    assert_eq!(detail(&body), "Invalid or missing per-worker key");
    let (status, body) = beat(&env, "box-known", &env.fleet_key, Some("de")).await;
    assert_eq!(status, 401);
    assert_eq!(detail(&body), "Ungültiger oder fehlender Worker-Schlüssel");
}

/// The log names a worker that never completed its enrollment once, and once more only when it
/// joined in between. A child process sends the heartbeats, so that this test can read its log.
#[tokio::test]
async fn the_log_names_a_worker_that_never_completed_its_enrollment_once() {
    const CHILD: &str = "CASHPILOT_TEST_NEVER_COMPLETED_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "the_log_names_a_worker_that_never_completed_its_enrollment_once",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success(), "{log}");
        let lines: Vec<_> = log.lines().filter(|l| l.contains("box-stuck")).collect();
        assert_eq!(lines.len(), 2, "{log}");
        for line in lines {
            for words in ["WARNING: ", "24 hours", "1.0.0+", "/data", "remove it"] {
                assert!(line.contains(words), "{words}: {line}");
            }
        }
        let said = String::from_utf8_lossy(&child.stdout);
        let keys: Vec<_> = said
            .lines()
            .filter_map(|l| l.split_once("key of this test: ").map(|(_, key)| key))
            .collect();
        assert_eq!(keys.len(), 2, "{said}");
        assert!(keys.iter().all(|key| !log.contains(key)), "{log}");
        return;
    }
    let env = common::setup_server();
    let own = enroll(&env, "box-stuck").await;
    println!("\nkey of this test: {own}");
    println!("key of this test: {}", env.fleet_key);
    for _ in 0..2 {
        never_completed(&env);
        for _ in 0..3 {
            let (status, _) = beat(&env, "box-stuck", &env.fleet_key, None).await;
            assert_eq!(status, 401);
        }
        assert_eq!(beat(&env, "box-stuck", &own, None).await.0, 200);
    }
}

#[tokio::test]
async fn server_enrolls_3x_style_worker_with_reissue_then_sends_own_key() {
    let env = common::setup_server();
    let admin = admin_key();
    let (worker_url, hits, auths, handle) = spawn_recording_worker().await;

    let cid = "33333333333333333333333333333333";
    let hb_body = json!({
        "name": "box-3x",
        "client_id": cid,
        "url": worker_url,
        "containers": [],
        "system_info": {"os": "Linux", "docker_available": true, "version": "3.7.15"}
    });

    // Heartbeat 1 with shared fleet key issues a per-worker key.
    let (st1, hb1) = send_json(
        &env.app,
        Method::POST,
        "/api/workers/heartbeat",
        &env.fleet_key,
        Some(hb_body.clone()),
    )
    .await;
    assert_eq!(st1, StatusCode::OK);
    let worker_id = hb1["worker_id"].as_i64().unwrap();
    let own_key = hb1["worker_key"].as_str().unwrap().to_owned();

    // Lost-reply reissue within the confirmation window returns the same key.
    let (st1b, hb1b) = send_json(
        &env.app,
        Method::POST,
        "/api/workers/heartbeat",
        &env.fleet_key,
        Some(hb_body.clone()),
    )
    .await;
    assert_eq!(st1b, StatusCode::OK);
    assert_eq!(hb1b["worker_key"].as_str(), Some(own_key.as_str()));

    // Before Heartbeat 2 confirms, server refuses outbound commands with 503.
    let (pre_st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(pre_st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Heartbeat 2 with own key confirms the worker.
    let (st2, hb2) = send_json(
        &env.app,
        Method::POST,
        "/api/workers/heartbeat",
        &own_key,
        Some(hb_body),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    assert!(hb2.get("worker_key").is_none());

    // After confirmation, server calls the worker with its own key.
    let (post_st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/services/honeygain/stop?worker_id={worker_id}"),
        &admin,
        None,
    )
    .await;
    assert_eq!(post_st, StatusCode::OK);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        auths.lock().unwrap().as_slice(),
        &[format!("Bearer {own_key}")]
    );

    handle.abort();
}
