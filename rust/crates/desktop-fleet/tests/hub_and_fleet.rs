use axum::body::Body;
use axum::http::{Request, StatusCode};
use cashpilot_desktop_app::{BoxFuture, FakeKeychain};
use cashpilot_desktop_fleet::{
    ASK_IDENTITY, ASK_REPLACE, ASK_STEP_UP, ASK_WORKER_CHANGED, CMD_REMOVE, CMD_STOP,
    FleetAuthAction, FleetStateInputs, HubState, LEGACY_DESKTOP_MARKER, LeadServiceMeta,
    RemoteDeployAnswer, RemoteDeploySpec, RemoteDeployState, WorkerClientError,
    WorkerCommandTransport, WorkerDeployRequest, add_fleet_device, classify_fleet_auth,
    command_worker_copy, deploy_to_worker, ensure_fleet_api_key, fleet_reach, fleet_reports,
    fleet_url_for, get_fleet_state, hash_fleet_key, hub_router, remove_fleet_device,
    sign_step_up_approval,
};
use cashpilot_desktop_runtime::config::CONFIG_FILE;
use cashpilot_desktop_runtime::keychain::Secret;
use cashpilot_store_desktop::Store;
use chrono::Utc;
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn open_test_db() -> (TempDir, Connection) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    drop(store);
    let conn = Connection::open(dir.path().join(cashpilot_store_desktop::DATABASE_NAME)).unwrap();
    (dir, conn)
}

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        builder = builder.header("authorization", a);
    }
    let req = if let Some(b) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

/// F13: Hub GET /api/health returns 200 with legacy Desktop marker; POST returns 405.
#[tokio::test]
async fn f13_hub_health_route() {
    let (_dir, conn) = open_test_db();
    let state = Arc::new(HubState::new(conn, [7u8; 32], false, false, None));
    let app = hub_router(state);

    let (status, body) = send_json(&app, "GET", "/api/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["app"], LEGACY_DESKTOP_MARKER);

    let (status, _) = send_json(&app, "POST", "/api/health", None, None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

/// F14 bug-shaped test: When hub is disabled AND fleet key is unconfigured,
/// POST /api/workers/heartbeat must still return 403 (with "CashPilot Desktop" marker),
/// NOT 503 "fleet key not configured" (Go fleet_server.go:235-262).
#[tokio::test]
async fn f14_hub_disabled_beats_unconfigured_key_and_rejects_desktop_spoke() {
    let (_dir, conn) = open_test_db();
    let state = Arc::new(HubState::new(conn, [7u8; 32], false, false, None));
    let app = hub_router(Arc::clone(&state));

    let (status, body) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        None,
        Some(json!({"name": "w1"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["app"], LEGACY_DESKTOP_MARKER);

    // Enable hub + set key: another Desktop spoke must still be refused with 403.
    state.set_fleet_server_enabled(true);
    *state.fleet_key.lock().unwrap() = Some(Secret::new("shared-bootstrap-key".to_owned()));
    let (status, body) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some("Bearer shared-bootstrap-key"),
        Some(json!({
            "name": "other-pc",
            "system_info": { "device_type": "Desktop" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["app"], LEGACY_DESKTOP_MARKER);
}

/// F14 + D14: Android heartbeat with object-shaped `apps` AND worker per-worker key
/// enrollment/confirmation cutover (shared key refused once own key is confirmed).
#[tokio::test]
async fn f14_d14_android_object_apps_and_per_worker_key_cutover() {
    let (_dir, conn) = open_test_db();
    let state = Arc::new(HubState::new(
        conn,
        [9u8; 32],
        true,
        false,
        Some(Secret::new("shared-secret-key".to_owned())),
    ));
    state.set_own_egress_ip("1.1.1.1");
    let app = hub_router(Arc::clone(&state));

    // D14: Android sends object-shaped apps (`{"slug": ..., "running": true, "notification_active": true}`)
    // plus a bare string slug. Without the custom Visitor, this fails to decode with 400.
    let (status, body) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some("Bearer shared-secret-key"),
        Some(json!({
            "name": "Pixel-9",
            "client_id": "android-1",
            "apps": [
                {"slug": "honeygain", "running": true, "notification_active": true},
                "earnapp"
            ],
            "system_info": { "os": "Android 15", "device_type": "android", "egress_ip": "9.9.9.9" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let issued_key = body["worker_key"].as_str().unwrap().to_owned();
    assert!(!issued_key.is_empty());
    // Mobile heartbeats do not get fleet_exits.
    assert!(body.get("fleet_exits").is_none());

    // Confirm the per-worker key by presenting it.
    let (status, body2) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some(&format!("Bearer {issued_key}")),
        Some(json!({
            "name": "Pixel-9",
            "apps": [{"slug": "honeygain", "running": true}],
            "system_info": { "os": "Android 15", "device_type": "android" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body2.get("worker_key").is_none());

    // Once confirmed, the shared bootstrap key MUST be rejected with 401.
    let (status, _) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some("Bearer shared-secret-key"),
        Some(json!({
            "name": "Pixel-9",
            "system_info": { "os": "Android 15", "device_type": "android" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Worker heartbeat returns fleet_exits containing both hub's own IP and worker's public IPv4.
    let (status, wbody) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some("Bearer shared-secret-key"),
        Some(json!({
            "name": "nuc-worker",
            "url": "http://192.168.1.50:8081",
            "client_id": "cid-nuc",
            "containers": [{"slug": "traffmonetizer", "status": "running", "instance": 1}],
            "system_info": {
                "os": "linux",
                "arch": "amd64",
                "egress_ip": "8.8.4.4",
                "features": ["instances", 123]
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let exits = wbody["fleet_exits"].as_array().unwrap();
    assert!(exits.iter().any(|v| v == "1.1.1.1"));
    assert!(exits.iter().any(|v| v == "8.8.4.4"));
    // Mobile's carrier IP must NOT be in fleet_exits.
    assert!(!exits.iter().any(|v| v == "9.9.9.9"));
}

#[test]
fn classify_fleet_auth_matrix() {
    let own_hash = hash_fleet_key("worker-own");
    assert_eq!(
        classify_fleet_auth("", false, "shared", "shared"),
        FleetAuthAction::Issue
    );
    assert_eq!(
        classify_fleet_auth(&own_hash, false, "shared", "shared"),
        FleetAuthAction::Issue
    );
    assert_eq!(
        classify_fleet_auth(&own_hash, false, "worker-own", "shared"),
        FleetAuthAction::Ok
    );
    assert_eq!(
        classify_fleet_auth(&own_hash, true, "shared", "shared"),
        FleetAuthAction::Reject
    );
    assert_eq!(
        classify_fleet_auth(&own_hash, true, "wrong", "shared"),
        FleetAuthAction::Reject
    );
}

/// F01, F02, F03: GetFleetState, AddFleetDevice, RemoveFleetDevice (refuses local id <= 0).
#[test]
fn f01_f02_f03_fleet_state_add_and_remove() {
    let (_dir, conn) = open_test_db();
    let master = [3u8; 32];
    let inputs = FleetStateInputs {
        conn: &conn,
        master_key: &master,
        hostname: "my-mac",
        hostname_prefix: "cashpilot",
        fleet_bind_address: "0.0.0.0",
        fleet_port: 8085,
        fleet_server_enabled: true,
        joined: false,
        listen_addr: "0.0.0.0:8085",
        lan_address: "192.168.1.10",
        fleet_key: "super-secret-fleet-key",
        visible_services_count: 12,
        local_miners: None,
        now: Utc::now(),
    };

    // F01: initial state has local desktop device id=0.
    let st = get_fleet_state(&inputs).unwrap();
    assert_eq!(st.devices.len(), 1);
    assert_eq!(st.devices[0].id, 0);
    assert_eq!(st.devices[0].kind, "desktop");
    assert_eq!(st.ui_url, "http://192.168.1.10:8085");
    assert!(st.reach.open);
    // Debug must redact api_key and snippets.
    let dbg = format!("{st:?}");
    assert!(!dbg.contains("super-secret-fleet-key"));

    // F02: AddFleetDevice rejects empty name and accepts valid worker.
    let empty = BTreeMap::new();
    assert!(add_fleet_device(&inputs, &empty).is_err());

    let mut vals = BTreeMap::new();
    vals.insert("name".to_owned(), "lab-box".to_owned());
    vals.insert("kind".to_owned(), "worker".to_owned());
    vals.insert("endpoint".to_owned(), "http://192.168.1.55:8081".to_owned());
    vals.insert("services".to_owned(), "honeygain, earnapp".to_owned());
    let st2 = add_fleet_device(&inputs, &vals).unwrap();
    assert_eq!(st2.devices.len(), 2);
    let added_id = st2.devices[1].id;
    assert!(added_id > 0);
    assert_eq!(st2.devices[1].services, vec!["honeygain", "earnapp"]);

    // F03: RemoveFleetDevice refuses id <= 0 and deletes remote id.
    assert!(remove_fleet_device(&inputs, 0).is_err());
    assert!(remove_fleet_device(&inputs, -1).is_err());
    let st3 = remove_fleet_device(&inputs, added_id).unwrap();
    assert_eq!(st3.devices.len(), 1);
}

/// F30: Fleet reach check & URL resolution.
#[test]
fn f30_fleet_reach_and_url() {
    let r1 = fleet_reach(true, "127.0.0.1:8085", "127.0.0.1", 8085);
    assert!(!r1.open);
    assert!(r1.this_pc_only);
    assert!(!r1.restart_pending);

    let r2 = fleet_reach(true, "0.0.0.0:8085", "192.168.1.5", 8085);
    assert!(r2.open);
    assert!(r2.restart_pending);

    let r3 = fleet_reach(false, "0.0.0.0:8085", "0.0.0.0", 8085);
    assert!(!r3.open);
    assert!(r3.hub_off);

    assert_eq!(
        fleet_url_for("0.0.0.0:8085", || "192.168.1.20".to_owned()),
        "http://192.168.1.20:8085"
    );
    assert_eq!(
        fleet_url_for("127.0.0.1:8085", || "192.168.1.20".to_owned()),
        "http://127.0.0.1:8085"
    );
}

/// F31: Fleet API key creation, reuse, and migration from legacy config.json `fleetApiKey`.
#[test]
fn f31_ensure_fleet_api_key_migrates_legacy_and_reuses() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);

    // Legacy plaintext fleetApiKey in config.json is preserved and stripped from config.json.
    fs::write(
        dir.path().join(CONFIG_FILE),
        r#"{"fleetApiKey":"legacy-token-123","displayCurrency":"USD"}"#,
    )
    .unwrap();
    let k1 = ensure_fleet_api_key(dir.path(), &kc).unwrap();
    assert_eq!(k1.expose(), "legacy-token-123");
    let cfg_after = fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
    assert!(!cfg_after.contains("legacy-token-123"));
    assert!(!cfg_after.contains("fleetApiKey"));

    // Subsequent calls reuse the stored key.
    let k2 = ensure_fleet_api_key(dir.path(), &kc).unwrap();
    assert_eq!(k2.expose(), "legacy-token-123");

    // Fresh install mints a 32-byte base64url key (43 chars).
    let fresh_dir = TempDir::new().unwrap();
    let fresh_kc = FakeKeychain::new(true);
    let minted = ensure_fleet_api_key(fresh_dir.path(), &fresh_kc).unwrap();
    assert_eq!(minted.expose().len(), 43);
}

struct FakeWorkerTransport {
    state: Mutex<RemoteDeployState>,
    deployed: Mutex<Vec<(String, RemoteDeploySpec)>>,
    commands: Mutex<Vec<(String, String, i32)>>,
}

impl WorkerCommandTransport for FakeWorkerTransport {
    fn deploy_state<'a>(
        &'a self,
        _base_url: &'a str,
        _auth_key: &'a str,
        _slug: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployState, WorkerClientError>> {
        Box::pin(async move { Ok(self.state.lock().unwrap().clone()) })
    }

    fn deploy<'a>(
        &'a self,
        _base_url: &'a str,
        _auth_key: &'a str,
        slug: &'a str,
        spec: &'a RemoteDeploySpec,
        _checked: bool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployAnswer, WorkerClientError>> {
        Box::pin(async move {
            self.deployed
                .lock()
                .unwrap()
                .push((slug.to_owned(), spec.clone()));
            Ok(RemoteDeployAnswer {
                container_id: "abcdef1234567890".to_owned(),
                kept_mounts: Vec::new(),
            })
        })
    }

    fn command<'a>(
        &'a self,
        _base_url: &'a str,
        _auth_key: &'a str,
        slug: &'a str,
        command: &'a str,
        instance: i32,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), WorkerClientError>> {
        Box::pin(async move {
            self.commands
                .lock()
                .unwrap()
                .push((slug.to_owned(), command.to_owned(), instance));
            Ok(())
        })
    }
}

/// F11 & F12: DeployToWorker (worker_changed, replace_existing, identity_in_use, step_up_required
/// with HMAC signing) and CommandWorkerCopy (stop/remove updating stored report).
#[tokio::test]
async fn f11_f12_deploy_to_worker_and_command_worker_copy() {
    let (_dir, conn) = open_test_db();
    let master = [5u8; 32];
    let now = Utc::now();

    // Seed an online worker with a confirmed per-worker key.
    let hub = Arc::new(HubState::new(
        conn,
        master,
        true,
        false,
        Some(Secret::new("shared-key".to_owned())),
    ));
    let app = hub_router(Arc::clone(&hub));
    let (st, body) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some("Bearer shared-key"),
        Some(json!({
            "name": "worker-1",
            "url": "http://192.168.1.80:8081",
            "client_id": "cid-w1",
            "containers": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let worker_id = body["worker_id"].as_i64().unwrap();
    let worker_key = body["worker_key"].as_str().unwrap().to_owned();
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some(&format!("Bearer {worker_key}")),
        Some(json!({
            "name": "worker-1",
            "url": "http://192.168.1.80:8081",
            "client_id": "cid-w1",
            "containers": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: true,
            container: "11223344556677889900".to_owned(),
        }),
        deployed: Mutex::new(Vec::new()),
        commands: Mutex::new(Vec::new()),
    };
    let svc = LeadServiceMeta {
        slug: "earnapp".to_owned(),
        name: "EarnApp".to_owned(),
        default_image: "earnapp/earnapp:latest".to_owned(),
        keeps_identity: true,
        per_device_keys: vec!["EARNAPP_UUID".to_owned()],
    };
    drop(app);
    let conn_guard = Arc::try_unwrap(hub)
        .ok()
        .unwrap()
        .conn
        .into_inner()
        .unwrap();

    // 1. Stale worker_identity -> asks worker_changed.
    let r_changed = deploy_to_worker(
        &conn_guard,
        &master,
        "shared-key",
        false,
        true,
        &svc,
        &WorkerDeployRequest {
            worker_id,
            worker_identity: "other@http://192.168.1.99:8081".to_owned(),
            ..WorkerDeployRequest::default()
        },
        &transport,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(r_changed.ask, ASK_WORKER_CHANGED);
    let good_identity = r_changed.worker_identity.clone();

    // 2. Existing container without replace_existing -> asks replace_existing naming the container.
    let r_replace = deploy_to_worker(
        &conn_guard,
        &master,
        "shared-key",
        false,
        true,
        &svc,
        &WorkerDeployRequest {
            worker_id,
            worker_identity: good_identity.clone(),
            ..WorkerDeployRequest::default()
        },
        &transport,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(r_replace.ask, ASK_REPLACE);
    assert_eq!(r_replace.expected_container, "11223344556677889900");

    // 3. Shared identity when local deployment exists -> asks identity_in_use.
    conn_guard
        .execute(
            "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at) \
             VALUES('earnapp','local1','ea','img','running','docker',datetime('now'),datetime('now'))",
            [],
        )
        .unwrap();
    let mut vals = BTreeMap::new();
    vals.insert("EARNAPP_UUID".to_owned(), "sdk-node-123".to_owned());
    let r_ident = deploy_to_worker(
        &conn_guard,
        &master,
        "shared-key",
        false,
        true,
        &svc,
        &WorkerDeployRequest {
            worker_id,
            worker_identity: good_identity.clone(),
            replace_existing: true,
            expected_container: "11223344556677889900".to_owned(),
            values: vals.clone(),
            ..WorkerDeployRequest::default()
        },
        &transport,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(r_ident.ask, ASK_IDENTITY);

    // 4. Custom image on identity-keeping service without confirmed -> asks step_up_required.
    let r_step = deploy_to_worker(
        &conn_guard,
        &master,
        "shared-key",
        false,
        true,
        &svc,
        &WorkerDeployRequest {
            worker_id,
            worker_identity: good_identity.clone(),
            replace_existing: true,
            expected_container: "11223344556677889900".to_owned(),
            allow_shared_identity: true,
            values: vals.clone(),
            image: "custom/earnapp:dev".to_owned(),
            confirmed: false,
        },
        &transport,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(r_step.ask, ASK_STEP_UP);

    // 5. All approvals given -> deploys with signed approval & marks copy running.
    let r_ok = deploy_to_worker(
        &conn_guard,
        &master,
        "shared-key",
        false,
        true,
        &svc,
        &WorkerDeployRequest {
            worker_id,
            worker_identity: good_identity,
            replace_existing: true,
            expected_container: "11223344556677889900".to_owned(),
            allow_shared_identity: true,
            values: vals,
            image: "custom/earnapp:dev".to_owned(),
            confirmed: true,
        },
        &transport,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(r_ok.ask.is_empty());
    assert_eq!(r_ok.container_id, "abcdef1234567890");
    let expected_sig = sign_step_up_approval(
        &worker_key,
        "earnapp",
        "custom/earnapp:dev",
        now.timestamp(),
    )
    .unwrap();
    assert_eq!(
        transport.deployed.lock().unwrap()[0].1.approval,
        expected_sig
    );

    // F12: CommandWorkerCopy stop -> marks exited; remove -> drops copy from report.
    let msg = command_worker_copy(
        &conn_guard,
        &master,
        "shared-key",
        false,
        true,
        worker_id,
        "earnapp",
        CMD_STOP,
        1,
        &transport,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(msg.contains("stop"));
    let reps = fleet_reports(&conn_guard).unwrap();
    assert_eq!(reps[&worker_id].containers[0].status, "exited");

    let _ = command_worker_copy(
        &conn_guard,
        &master,
        "shared-key",
        false,
        true,
        worker_id,
        "earnapp",
        CMD_REMOVE,
        1,
        &transport,
        now,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let reps2 = fleet_reports(&conn_guard).unwrap();
    assert!(reps2[&worker_id].containers.is_empty());
}
