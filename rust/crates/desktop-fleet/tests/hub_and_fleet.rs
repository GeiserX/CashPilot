use axum::body::Body;
use axum::http::{Request, StatusCode};
use cashpilot_desktop_app::i18n::say;
use cashpilot_desktop_app::{BoxFuture, FakeKeychain, KeychainError};
use cashpilot_desktop_fleet::{
    ACTION_CUSTOM_IMAGE, ASK_IDENTITY, ASK_REPLACE, ASK_STEP_UP, ASK_WORKER_CHANGED, CMD_REMOVE,
    CMD_RESTART, CMD_START, CMD_STOP, FleetAuthAction, FleetCopies, FleetDevice, FleetStateInputs,
    HubState, KeptMount, LEGACY_DESKTOP_MARKER, LeadDeployHost, LeadServiceMeta, MountSpec,
    RemoteDeployAnswer, RemoteDeploySpec, RemoteDeployState, WorkerClientError,
    WorkerCommandTransport, WorkerDeployRequest, WorkerDeployResult, add_fleet_device,
    after_remote_remove, classify_fleet_auth, command_worker_copy, copies_left, deploy_to_worker,
    drop_fleet_service, ensure_fleet_api_key, fleet_reach, fleet_reports, fleet_url_for,
    get_fleet_state, hash_fleet_key, hub_router, list_fleet_devices, mark_fleet_copy,
    remove_fleet_device, sign_step_up_with_nonce, step_up_deploy_target, upsert_fleet_device,
    valid_worker_base_url, worker_targets,
};
use cashpilot_desktop_runtime::keychain::{FALLBACK_FLEET_KEY, Secret};
use cashpilot_store_desktop::Store;
use chrono::Utc;
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// A LAN peer for requests driven through the router without a socket (the hub refuses
/// a request with no peer address).
fn lan_peer() -> std::net::SocketAddr {
    "192.168.1.50:51000".parse().unwrap()
}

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
    let state = Arc::new(
        HubState::new(Arc::new(Mutex::new(conn)), [7u8; 32], false, false, None)
            .with_test_remote_addr(lan_peer()),
    );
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
    let state = Arc::new(
        HubState::new(Arc::new(Mutex::new(conn)), [7u8; 32], false, false, None)
            .with_test_remote_addr(lan_peer()),
    );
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
    let (dir, conn) = open_test_db();
    let state = Arc::new(
        HubState::new(
            Arc::new(Mutex::new(conn)),
            [9u8; 32],
            true,
            false,
            Some(Secret::new("shared-secret-key".to_owned())),
        )
        .with_own_egress_fn(Arc::new(|| "1.1.1.1".to_owned()))
        .with_test_remote_addr(lan_peer()),
    );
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
    // Both app forms reached the inventory (read before the next heartbeat replaces it).
    let id = body["worker_id"].as_i64().unwrap();
    assert_eq!(
        services_of(&lead_conn(&dir), id),
        vec!["honeygain", "earnapp"]
    );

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
    // The fleet key is nowhere in the answer. The masked snippets are the ones a copy
    // makes, with another key.
    let sent = serde_json::to_value(&st).unwrap();
    assert!(!format!("{st:?}{sent}").contains(inputs.fleet_key));
    assert!(sent.get("apiKey").is_none());
    assert_eq!(sent["apiKeySaved"], true);
    let (worker, mobile) =
        cashpilot_desktop_app::fleet_snippets(&st.ui_url, inputs.fleet_key, "cashpilot");
    assert!(worker.contains(inputs.fleet_key) && mobile.contains(inputs.fleet_key));
    let masked = |text: String| text.replace(inputs.fleet_key, cashpilot_desktop_app::KEY_MASK);
    assert_eq!(st.worker_snippet, masked(worker));
    assert_eq!(st.mobile_snippet, masked(mobile));
    let none = get_fleet_state(&FleetStateInputs {
        fleet_key: "",
        local_miners: None,
        ..inputs
    })
    .unwrap();
    assert!(!none.api_key_saved);
    assert!(none.worker_snippet.contains("CASHPILOT_API_KEY=\n"));

    // F02: AddFleetDevice rejects empty name and accepts valid worker.
    let empty = BTreeMap::new();
    let copies = FleetCopies::new();
    assert!(add_fleet_device(&conn, &copies, &empty, inputs.now).is_err());

    let mut vals = BTreeMap::new();
    vals.insert("name".to_owned(), "lab-box".to_owned());
    vals.insert("kind".to_owned(), "worker".to_owned());
    vals.insert("endpoint".to_owned(), "http://192.168.1.55:8081".to_owned());
    vals.insert("services".to_owned(), "honeygain, earnapp".to_owned());
    add_fleet_device(&conn, &copies, &vals, inputs.now).unwrap();
    let st2 = get_fleet_state(&inputs).unwrap();
    assert_eq!(st2.devices.len(), 2);
    let added_id = st2.devices[1].id;
    assert!(added_id > 0);
    assert_eq!(st2.devices[1].services, vec!["honeygain", "earnapp"]);

    // F03: RemoveFleetDevice refuses id <= 0 and deletes remote id.
    assert!(remove_fleet_device(&conn, &copies, 0).is_err());
    assert!(remove_fleet_device(&conn, &copies, -1).is_err());
    remove_fleet_device(&conn, &copies, added_id).unwrap();
    let st3 = get_fleet_state(&inputs).unwrap();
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

/// F31 / M2: Fleet API key creation, reuse, and refusal when keychain is locked (never mints).
#[test]
fn f31_ensure_fleet_api_key_refuses_locked_keychain_and_reuses() {
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(true);

    // Locked keychain MUST refuse and MUST NOT mint a replacement key or write a fallback file.
    kc.set_get_error(Some(KeychainError::LockedOrDenied(
        "keychain locked".to_owned(),
    )));
    let err = ensure_fleet_api_key(dir.path(), &kc).unwrap_err();
    assert!(
        err.to_ascii_lowercase().contains("locked") || err.to_ascii_lowercase().contains("denied"),
        "expected lock refusal, got: {err}"
    );
    assert!(
        !dir.path().join(FALLBACK_FLEET_KEY).exists(),
        "locked keychain must never write a fallback fleet key"
    );
    assert!(
        kc.is_empty(),
        "locked keychain must never be given a replacement key"
    );

    // Once unlocked, fresh install mints a 32-byte base64url key (43 chars) and reuses it.
    kc.set_get_error(None);
    let minted = ensure_fleet_api_key(dir.path(), &kc).unwrap();
    assert_eq!(minted.expose().len(), 43);
    let reused = ensure_fleet_api_key(dir.path(), &kc).unwrap();
    assert_eq!(reused.expose(), minted.expose());
}

/// F31: an optional keychain that cannot be read right now may still hold another data
/// folder's fleet key. The new key then goes to this folder's fallback file only, and
/// the shared entry is never replaced (the desktop app's policy, `app.rs`).
#[test]
fn f31_inconclusive_read_never_replaces_the_shared_fleet_key() {
    use cashpilot_desktop_app::Keychain;
    let dir = TempDir::new().unwrap();
    let kc = FakeKeychain::new(false);
    let shared = format!("shared-{}", "fleet-value");
    kc.set(
        cashpilot_desktop_runtime::keychain::KEYRING_SERVICE,
        cashpilot_desktop_runtime::keychain::ACCOUNT_FLEET_KEY,
        &Secret::new(shared.clone()),
    )
    .unwrap();
    kc.set_get_error(Some(KeychainError::Unavailable("dbus timeout".to_owned())));
    let minted = ensure_fleet_api_key(dir.path(), &kc).unwrap();
    assert_ne!(minted.expose(), shared);
    assert_eq!(
        std::fs::read_to_string(dir.path().join(FALLBACK_FLEET_KEY))
            .unwrap()
            .trim(),
        minted.expose()
    );
    kc.set_get_error(None);
    let kept = kc
        .get(
            cashpilot_desktop_runtime::keychain::KEYRING_SERVICE,
            cashpilot_desktop_runtime::keychain::ACCOUNT_FLEET_KEY,
        )
        .unwrap();
    assert_eq!(kept.expose(), shared, "the shared entry was replaced");
}

/// F31: a keychain that is locked or denies the read still hands back this folder's
/// saved fallback key (Go `FleetKey`, `config.go:684-694`), on an optional and an
/// always-present keychain alike. Nothing is minted and the shared entry is not
/// written.
#[test]
fn f31_locked_keychain_keeps_the_folder_fallback_key() {
    for always_present in [false, true] {
        let dir = TempDir::new().unwrap();
        let kc = FakeKeychain::new(always_present);
        let saved = format!("saved-{}", "fallback-value");
        std::fs::write(dir.path().join(FALLBACK_FLEET_KEY), &saved).unwrap();
        kc.set_get_error(Some(KeychainError::LockedOrDenied(
            "keychain locked".to_owned(),
        )));
        let got = ensure_fleet_api_key(dir.path(), &kc)
            .unwrap_or_else(|e| panic!("always_present={always_present}: {e}"));
        assert_eq!(got.expose(), saved, "always_present={always_present}");
        assert!(kc.is_empty(), "the shared entry was written");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(FALLBACK_FLEET_KEY)).unwrap(),
            saved
        );
    }
}

/// The real catalog from the repo root (never Go's embedded copy).
fn catalog_service(slug: &str) -> LeadServiceMeta {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../services");
    let catalog = cashpilot_catalog::Catalog::load(&root).expect("load repo catalog");
    LeadServiceMeta::from_catalog(catalog.get(slug).expect("catalog slug"))
}

#[derive(Default)]
struct FakeWorkerTransport {
    state: Mutex<RemoteDeployState>,
    /// What `deploy_state` answers after each lookup, in turn; `state` stays once
    /// these run out.
    later_states: Mutex<Vec<RemoteDeployState>>,
    legacy_exists: Mutex<bool>,
    legacy_error: Mutex<Option<WorkerClientError>>,
    deploy_error: Mutex<Option<WorkerClientError>>,
    deployed: Mutex<Vec<(String, RemoteDeploySpec, bool, Duration)>>,
    commands: Mutex<Vec<(String, String, i32, Duration)>>,
    /// The key of every request, also of a question.
    keys: Mutex<Vec<String>>,
}

impl WorkerCommandTransport for FakeWorkerTransport {
    fn deploy_state<'a>(
        &'a self,
        _base_url: &'a str,
        auth_key: &'a str,
        _slug: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployState, WorkerClientError>> {
        self.keys.lock().unwrap().push(auth_key.to_owned());
        Box::pin(async move {
            let mut state = self.state.lock().unwrap();
            let reply = state.clone();
            let mut later = self.later_states.lock().unwrap();
            if !later.is_empty() {
                *state = later.remove(0);
            }
            Ok(reply)
        })
    }

    fn legacy_deploy_target_exists<'a>(
        &'a self,
        _base_url: &'a str,
        auth_key: &'a str,
        _slug: &'a str,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<bool, WorkerClientError>> {
        self.keys.lock().unwrap().push(auth_key.to_owned());
        Box::pin(async move {
            if let Some(err) = self.legacy_error.lock().unwrap().take() {
                return Err(err);
            }
            Ok(*self.legacy_exists.lock().unwrap())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn deploy<'a>(
        &'a self,
        _base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        spec: &'a RemoteDeploySpec,
        checked: bool,
        timeout: Duration,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<RemoteDeployAnswer, WorkerClientError>> {
        self.keys.lock().unwrap().push(auth_key.to_owned());
        Box::pin(async move {
            self.deployed
                .lock()
                .unwrap()
                .push((slug.to_owned(), spec.clone(), checked, timeout));
            if let Some(err) = self.deploy_error.lock().unwrap().take() {
                return Err(err);
            }
            Ok(RemoteDeployAnswer {
                container_id: "abcdef1234567890".to_owned(),
                kept_mounts: vec![KeptMount {
                    target: "/data".to_owned(),
                    kept: "old-vol".to_owned(),
                    requested: "new-vol".to_owned(),
                }],
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn command<'a>(
        &'a self,
        _base_url: &'a str,
        auth_key: &'a str,
        slug: &'a str,
        command: &'a str,
        instance: i32,
        timeout: Duration,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), WorkerClientError>> {
        self.keys.lock().unwrap().push(auth_key.to_owned());
        Box::pin(async move {
            self.commands.lock().unwrap().push((
                slug.to_owned(),
                command.to_owned(),
                instance,
                timeout,
            ));
            Ok(())
        })
    }
}

/// A Desktop's credential store, hostname and prefix (Go `a.store`, `DeviceHostname`,
/// `cfg.HostnamePrefix`).
struct FakeHost {
    stored: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    fail_save: bool,
    hostname: String,
    prefix: String,
}

impl FakeHost {
    fn new(hostname: &str, prefix: &str) -> Self {
        Self {
            stored: Mutex::new(BTreeMap::new()),
            fail_save: false,
            hostname: hostname.to_owned(),
            prefix: prefix.to_owned(),
        }
    }
}

impl LeadDeployHost for FakeHost {
    fn stored_credentials(&self, slug: &str) -> Result<BTreeMap<String, String>, String> {
        Ok(self
            .stored
            .lock()
            .unwrap()
            .get(slug)
            .cloned()
            .unwrap_or_default())
    }
    fn save_credentials(
        &self,
        slug: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        if self.fail_save {
            return Err("keychain locked".to_owned());
        }
        self.stored
            .lock()
            .unwrap()
            .insert(slug.to_owned(), values.clone());
        Ok(())
    }
    fn local_hostname(&self) -> String {
        self.hostname.clone()
    }
    fn hostname_prefix(&self) -> String {
        self.prefix.clone()
    }
}

/// Seed one online worker with a confirmed per-worker key through the real hub.
async fn seed_worker(client_id: &str, arch: &str) -> (TempDir, Connection, i64) {
    let (dir, conn) = open_test_db();
    let hub = Arc::new(
        HubState::new(
            Arc::new(Mutex::new(conn)),
            [5u8; 32],
            true,
            false,
            Some(Secret::new("shared-key".to_owned())),
        )
        .with_test_remote_addr(lan_peer()),
    );
    let app = hub_router(Arc::clone(&hub));
    let body = json!({
        "name": "worker-1",
        "url": "http://192.168.1.80:8081",
        "client_id": client_id,
        "containers": [],
        "system_info": {"arch": arch},
    });
    let (st, resp) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some("Bearer shared-key"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    let worker_id = resp["worker_id"].as_i64().unwrap();
    let worker_key = resp["worker_key"].as_str().unwrap().to_owned();
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some(&format!("Bearer {worker_key}")),
        Some(body),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    drop(app);
    drop(hub);
    let conn = lead_conn(&dir);
    (dir, conn, worker_id)
}

async fn deploy(
    conn: &Connection,
    svc: &LeadServiceMeta,
    req: WorkerDeployRequest,
    host: &FakeHost,
    transport: &FakeWorkerTransport,
) -> Result<WorkerDeployResult, String> {
    deploy_to_worker(
        conn,
        &FleetCopies::new(),
        &[5u8; 32],
        false,
        true,
        svc,
        &req,
        host,
        transport,
        Utc::now(),
        CancellationToken::new(),
    )
    .await
}

const NAMED: &str = "1122334455667788990011223344556677889900112233445566778899001122";

/// The Fleet page and the questions before a deploy have the address of a worker without a login
/// in it. The saved address stays, and so does the reason why such a worker gets no command.
#[tokio::test]
async fn an_address_is_shown_without_its_login() {
    let (_dir, conn, id) = seed_worker("cid-w1", "x86_64").await;
    let typed = ["pass", "word", "12"].concat();
    let coded = format!("http://me%3A{typed}%40192.168.1.80:8081");
    // Saved, shown, whether the reason names the login, and whether a deploy goes on to a question.
    let cases = [
        (
            format!("http://me:{typed}@192.168.1.80:8081"),
            "http://192.168.1.80:8081",
            true,
            false,
        ),
        // A password with a slash: the host is "me", and the rest is a path.
        (
            format!("http://me:12/{typed}@192.168.1.80:8081"),
            "http://me",
            false,
            true,
        ),
        (coded, "", false, false),
        // Without a login, every letter stays. A user can also write a note.
        (
            "http://192.168.1.80:8081/".to_owned(),
            "http://192.168.1.80:8081/",
            false,
            true,
        ),
        ("in the kitchen".to_owned(), "in the kitchen", false, false),
    ];
    for (saved, shown, refused, asks) in cases {
        conn.execute(
            "UPDATE fleet_devices SET endpoint = ?1 WHERE id = ?2",
            rusqlite::params![saved, id],
        )
        .unwrap();
        let st = get_fleet_state(&FleetStateInputs {
            conn: &conn,
            master_key: &[5u8; 32],
            hostname: "my-mac",
            hostname_prefix: "cashpilot",
            fleet_bind_address: "0.0.0.0",
            fleet_port: 8085,
            fleet_server_enabled: true,
            joined: false,
            listen_addr: "0.0.0.0:8085",
            lan_address: "192.168.1.10",
            fleet_key: "",
            visible_services_count: 1,
            local_miners: None,
            now: Utc::now(),
        })
        .unwrap();
        let sent = serde_json::to_string(&st).unwrap();
        assert!(!sent.contains(&typed), "the Fleet page holds the login");
        assert_eq!(st.devices[1].endpoint, shown);
        assert_eq!(sent.contains("must not include credentials"), refused);
        let device = list_fleet_devices(&conn).unwrap().remove(0);
        assert!(device.endpoint == saved, "the saved address changed");

        let ask = deploy(
            &conn,
            &catalog_service("earnapp"),
            WorkerDeployRequest {
                worker_id: id,
                worker_identity: "cid-w1@http://192.168.1.99:8081".to_owned(),
                ..WorkerDeployRequest::default()
            },
            &FakeHost::new("my-mac", "cashpilot"),
            &FakeWorkerTransport::default(),
        )
        .await;
        assert!(!format!("{ask:?}").contains(&typed), "a question holds it");
        assert_eq!(ask.is_ok(), asks, "{shown}");
        if let Ok(ask) = ask {
            assert_eq!(ask.ask, ASK_WORKER_CHANGED);
            let digest = ask.worker_identity.strip_prefix("cid-w1@").unwrap();
            let hex = digest.bytes().all(|b| b.is_ascii_hexdigit());
            assert!(hex && digest.len() == 64, "the address is in {digest}");
        }
    }
}

/// A yes counts for one address. Another port or another path is another worker, also when the
/// address that the window shows stays the same.
#[tokio::test]
async fn another_port_or_path_needs_a_new_yes() {
    let (_dir, conn, id) = seed_worker("cid-w1", "x86_64").await;
    let ask = async |endpoint: &str, identity: &str| {
        let changed = conn.execute(
            "UPDATE fleet_devices SET endpoint = ?1 WHERE id = ?2",
            rusqlite::params![endpoint, id],
        );
        assert_eq!(changed.unwrap(), 1);
        let req = WorkerDeployRequest {
            worker_id: id,
            worker_identity: identity.to_owned(),
            ..WorkerDeployRequest::default()
        };
        let host = FakeHost::new("my-mac", "cashpilot");
        let svc = catalog_service("earnapp");
        let sent = FakeWorkerTransport::default();
        deploy(&conn, &svc, req, &host, &sent).await
    };
    // The host is "me" in both of the last two, and the window shows only that.
    let typed = ["pass", "word"].concat();
    let coded = |port: &str| format!("http://me:{port}/{typed}@192.168.1.80:8081");
    let paths = (coded("12"), coded("13"));
    for (before, after) in [
        ("http://192.168.1.80:8081", "http://192.168.1.80:8082"),
        ("http://192.168.1.80:8081/a", "http://192.168.1.80:8081/b"),
        (paths.0.as_str(), paths.1.as_str()),
    ] {
        let first = ask(before, "cid-w1@other").await.unwrap();
        assert_eq!(first.ask, ASK_WORKER_CHANGED);
        let bound = first.worker_identity;
        let again = ask(before, &bound).await;
        // The deploy goes on to the fields of the service, which are empty here.
        assert_eq!(again.unwrap_err(), "missing required fields: Node UUID");
        let other = ask(after, &bound).await.unwrap();
        assert!(other.ask == ASK_WORKER_CHANGED, "the yes went on");
        assert!(other.worker_identity != bound);
        assert!(other.message.contains("Your answers so far do not count"));
    }
}

/// Plain http to a public address would send the key of the worker in clear text. Nothing is
/// sent, and the reason says what to do and holds no login, path or key.
#[tokio::test]
async fn a_worker_on_plain_http_at_a_public_address_gets_nothing() {
    let (_dir, conn, id) = seed_worker("cid-w1", "x86_64").await;
    let use_instead = say("go.upstream.fail.plainHTTP", &[]);
    for (endpoint, sends) in [
        ("http://8.8.8.8:8081/attic-path", false),
        ("http://Worker.Example.com.:8081/attic-path", false),
        ("https://worker.example.com/attic-path", true),
        ("http://192.168.1.80:8081/attic-path", true),
    ] {
        let changed = conn.execute(
            "UPDATE fleet_devices SET endpoint = ?1 WHERE id = ?2",
            rusqlite::params![endpoint, id],
        );
        assert_eq!(changed.unwrap(), 1);
        let targets = worker_targets(&conn, &[5u8; 32], false, true, Utc::now()).unwrap();
        let reason = &targets[0].reason;
        let sent = FakeWorkerTransport::default();
        let req = WorkerDeployRequest {
            worker_id: id,
            ..WorkerDeployRequest::default()
        };
        let host = FakeHost::new("my-mac", "cashpilot");
        let deployed = deploy(&conn, &catalog_service("earnapp"), req, &host, &sent).await;
        let copies = FleetCopies::new();
        let commanded = command_worker_copy(
            &conn,
            &copies,
            &[5u8; 32],
            false,
            true,
            id,
            "earnapp",
            CMD_STOP,
            1,
            None,
            &sent,
            Utc::now(),
            CancellationToken::new(),
        )
        .await;
        let asked = sent.keys.lock().unwrap().len();
        assert_eq!(asked > 0, sends, "{endpoint}: {asked} requests");
        if sends {
            assert_eq!(reason, "");
            commanded.unwrap();
        } else {
            assert_eq!(reason, &format!("worker-1: {use_instead}"));
            assert_eq!(&deployed.unwrap_err(), reason);
            assert_eq!(&commanded.unwrap_err(), reason);
        }
    }
}

/// F11 & F12 over the real catalog's EarnApp: every ask in Go's order and wording
/// (`lead_workers.go:297-396`, `frontend/src/locales/en.json` `ask.*`), then a deploy and
/// its side effects, then CommandWorkerCopy with Go's timeouts and text
/// (`lead_workers.go:544-571`, `client.go:105-123`).
#[tokio::test]
async fn f11_f12_deploy_to_worker_and_command_worker_copy() {
    let (_dir, conn, worker_id) = seed_worker("cid-w1", "x86_64").await;
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: true,
            container: NAMED.to_owned(),
        }),
        ..FakeWorkerTransport::default()
    };
    let host = FakeHost::new("my-mac", "cashpilot");
    let svc = catalog_service("earnapp");

    // 1. Stale worker_identity -> worker_changed, Go en.json `ask.otherWorker`.
    let r = deploy(
        &conn,
        &svc,
        WorkerDeployRequest {
            worker_id,
            worker_identity: "other@http://192.168.1.99:8081".to_owned(),
            ..WorkerDeployRequest::default()
        },
        &host,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(r.ask, ASK_WORKER_CHANGED);
    assert_eq!(
        r.message,
        "worker-1 is not the worker you answered about: another CashPilot Club worker now reports under that name, at http://192.168.1.80:8081. Your answers so far do not count for it. Deploy EarnApp to it?"
    );
    let identity = r.worker_identity.clone();
    // Same client at another address -> `ask.newAddress`.
    let r = deploy(
        &conn,
        &svc,
        WorkerDeployRequest {
            worker_id,
            worker_identity: "cid-w1@http://192.168.1.99:8081".to_owned(),
            ..WorkerDeployRequest::default()
        },
        &host,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(
        r.message,
        "worker-1 now reports at a new address, http://192.168.1.80:8081. Your answers so far do not count for it. Deploy EarnApp to it?"
    );

    // 2. A named container -> `ask.replaceNamed` with the 12-char short ID.
    let mut vals = BTreeMap::new();
    vals.insert(
        "EARNAPP_UUID".to_owned(),
        "sdk-node-0123456789abcdef0123456789abcdef".to_owned(),
    );
    let r = deploy(
        &conn,
        &svc,
        WorkerDeployRequest {
            worker_id,
            worker_identity: identity.clone(),
            values: vals.clone(),
            ..WorkerDeployRequest::default()
        },
        &host,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(r.ask, ASK_REPLACE);
    assert_eq!(r.expected_container, NAMED);
    assert_eq!(
        r.message,
        "Redeploy EarnApp on worker-1? The existing container (112233445566) will be replaced, but its volumes are kept."
    );

    // 3. The device id already runs here -> `ask.sharedIdentity`.
    conn.execute(
        "INSERT INTO deployments(slug,container_id,name,image,status,runtime,created_at,updated_at) \
         VALUES('earnapp','local1','ea','img','running','docker',datetime('now'),datetime('now'))",
        [],
    )
    .unwrap();
    let approved = WorkerDeployRequest {
        worker_id,
        worker_identity: identity.clone(),
        replace_existing: true,
        expected_container: NAMED.to_owned(),
        values: vals.clone(),
        ..WorkerDeployRequest::default()
    };
    let r = deploy(&conn, &svc, approved.clone(), &host, &transport)
        .await
        .unwrap();
    assert_eq!(r.ask, ASK_IDENTITY);
    assert_eq!(
        r.message,
        "The Node UUID for EarnApp already runs on this computer. Two boxes on one device id look to the provider like one device, which it may merge or ban."
    );

    // 4. Another image for a service paid by device id -> `ask.stepUpDeviceID`.
    let r = deploy(
        &conn,
        &svc,
        WorkerDeployRequest {
            allow_shared_identity: true,
            image: "custom/earnapp:dev".to_owned(),
            ..approved.clone()
        },
        &host,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(r.ask, ASK_STEP_UP);
    assert_eq!(
        r.message,
        "EarnApp runs with a device id the provider pays by, so running another image than the catalog's needs your yes. Whatever runs in its container can read or replace it."
    );
    assert!(transport.deployed.lock().unwrap().is_empty());

    // 5. Every yes given -> deploys with the expected container and Go's timeout
    // (`DeployTimeout(0)` = 210 s, go_timeouts.json), saves the typed values,
    // clears the removal mark and keeps the kept-mount note.
    conn.execute(
        "INSERT INTO removed_services(slug, removed_at) VALUES('earnapp', datetime('now'))",
        [],
    )
    .unwrap();
    let r = deploy(
        &conn,
        &svc,
        WorkerDeployRequest {
            allow_shared_identity: true,
            image: "custom/earnapp:dev".to_owned(),
            confirmed: true,
            ..approved
        },
        &host,
        &transport,
    )
    .await
    .unwrap();
    assert!(r.ask.is_empty(), "{r:?}");
    assert_eq!(r.container_id, "abcdef1234567890");
    assert_eq!(
        r.notes,
        Some(vec![
            "/data stays on old-vol, where the running container keeps it, instead of new-vol"
                .to_owned()
        ])
    );
    assert!(r.credential_warning.is_empty());
    {
        let deployed = transport.deployed.lock().unwrap();
        let (_, spec, checked, timeout) = &deployed[0];
        assert!(*checked);
        assert_eq!(*timeout, Duration::from_secs(210));
        assert_eq!(spec.expected_container, NAMED);
        assert_eq!(spec.image, "custom/earnapp:dev");
        // EarnApp keeps no wallet identity: Go signs only critical services (`:398`).
        assert!(spec.approval.is_empty());
    }
    let removed: i64 = conn
        .query_row(
            "SELECT count(*) FROM removed_services WHERE slug='earnapp'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(removed, 0, "Go ClearRemovedMark (services/manager.go:1185)");
    assert_eq!(
        host.stored.lock().unwrap()["earnapp"]["EARNAPP_UUID"],
        "sdk-node-0123456789abcdef0123456789abcdef"
    );

    // F12: stop -> exited, Go `CommandTimeout("stop", 0, false)` = 60 s (go_timeouts.json);
    // the text is en.json `commandDone`.
    let msg = command_worker_copy(
        &conn,
        &FleetCopies::new(),
        &[5u8; 32],
        false,
        true,
        worker_id,
        "earnapp",
        CMD_STOP,
        1,
        Some(&svc),
        &transport,
        Utc::now(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(msg, "earnapp on worker-1 stopped.");
    assert_eq!(
        transport.commands.lock().unwrap()[0].3,
        Duration::from_secs(60)
    );
    let reps = fleet_reports(&conn).unwrap();
    assert_eq!(reps[&worker_id].containers[0].status, "exited");

    let msg = command_worker_copy(
        &conn,
        &FleetCopies::new(),
        &[5u8; 32],
        false,
        true,
        worker_id,
        "earnapp",
        CMD_REMOVE,
        2,
        Some(&svc),
        &transport,
        Utc::now(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(
        msg,
        "Copy 2 of earnapp on worker-1 removed; its data is kept for a later deploy."
    );
    let err = command_worker_copy(
        &conn,
        &FleetCopies::new(),
        &[5u8; 32],
        false,
        true,
        worker_id,
        "earnapp",
        "kill",
        1,
        None,
        &transport,
        Utc::now(),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "unknown command \"kill\": use stop, start, restart or remove"
    );
}

/// M-A, M-B, M-C end to end: the spec DeployToWorker sends for the Go vector case
/// `tm_desktop_fallback_prefill` (worker 1, client `c1`, arch `ARM64`, prefix `a--b`,
/// no local hostname) is byte-for-byte the spec Go's `BuildDeploySpec` produced
/// (`client_spec.go`, `lead_workers.go:307-327`, go_deploy_spec_cases.json).
#[tokio::test]
async fn ma_deploy_sends_go_spec_for_worker_arch_prefix_and_stored_token() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("vectors/go_deploy_spec_cases.json")).unwrap();
    let case = cases
        .iter()
        .find(|c| c["name"] == "tm_desktop_fallback_prefill")
        .unwrap();
    let (_dir, conn, worker_id) = seed_worker("c1", "ARM64").await;
    assert_eq!(worker_id, case["worker_id"].as_i64().unwrap());
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: false,
            container: "none".to_owned(),
        }),
        ..FakeWorkerTransport::default()
    };
    let host = FakeHost::new("", "a--b");
    let typed: BTreeMap<String, String> = serde_json::from_value(case["typed"].clone()).unwrap();
    let svc = catalog_service("traffmonetizer");
    let r = deploy(
        &conn,
        &svc,
        WorkerDeployRequest {
            worker_id,
            values: typed,
            ..WorkerDeployRequest::default()
        },
        &host,
        &transport,
    )
    .await
    .unwrap();
    assert!(r.ask.is_empty(), "{r:?}");
    let mut sent = serde_json::to_value(&transport.deployed.lock().unwrap()[0].1).unwrap();
    // Go sends `expected_container: "none"` for an absent named container (:410-412);
    // the vector is BuildDeploySpec's output before that step.
    assert_eq!(sent["expected_container"], "none");
    sent.as_object_mut().unwrap().remove("expected_container");
    assert_eq!(sent, case["spec"]);

    // M-A: a token only in this Desktop's store reaches the worker (Go
    // `tm_token_only_in_store`), through `deploy` with nothing typed, with the same
    // prefix and arch logic.
    let case = cases
        .iter()
        .find(|c| c["name"] == "tm_token_only_in_store")
        .unwrap();
    let (_dir, conn, worker_id) = seed_worker(
        case["client_id"].as_str().unwrap(),
        case["worker_arch"].as_str().unwrap(),
    )
    .await;
    let stored: BTreeMap<String, String> = serde_json::from_value(case["stored"].clone()).unwrap();
    let host = FakeHost::new(
        case["local_hostname"].as_str().unwrap(),
        case["prefix"].as_str().unwrap(),
    );
    host.stored
        .lock()
        .unwrap()
        .insert("traffmonetizer".to_owned(), stored);
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: false,
            container: "none".to_owned(),
        }),
        ..FakeWorkerTransport::default()
    };
    let r = deploy(
        &conn,
        &svc,
        WorkerDeployRequest {
            worker_id,
            values: BTreeMap::new(),
            ..WorkerDeployRequest::default()
        },
        &host,
        &transport,
    )
    .await
    .unwrap();
    assert!(r.ask.is_empty(), "{r:?}");
    let mut sent = serde_json::to_value(&transport.deployed.lock().unwrap()[0].1).unwrap();
    sent.as_object_mut().unwrap().remove("expected_container");
    assert_eq!(
        sent, case["spec"],
        "the stored token did not reach the worker"
    );
}

/// M-G: a credential save that fails still deploys and returns Go's warning
/// (`lead_workers.go:487-494`, en.json `credentialsNotSaved`).
#[tokio::test]
async fn mg_credential_save_failure_is_a_warning() {
    let (_dir, conn, worker_id) = seed_worker("cid-w1", "x86_64").await;
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: false,
            container: "none".to_owned(),
        }),
        ..FakeWorkerTransport::default()
    };
    let mut host = FakeHost::new("my-mac", "cashpilot");
    host.fail_save = true;
    let mut vals = BTreeMap::new();
    vals.insert("TRAFFMONETIZER_TOKEN".to_owned(), "tok".to_owned());
    let r = deploy(
        &conn,
        &catalog_service("traffmonetizer"),
        WorkerDeployRequest {
            worker_id,
            values: vals,
            ..WorkerDeployRequest::default()
        },
        &host,
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(r.container_id, "abcdef1234567890");
    assert_eq!(
        r.credential_warning,
        "CashPilot Club could not save the credentials on this computer."
    );
}

/// m-h: a worker that cannot name its container answers a legacy lookup; a failed
/// lookup is an error (Go `:357-360`), and a refusal re-reads the deploy state
/// (`:421-451`).
#[tokio::test]
async fn mh_legacy_lookup_and_refusal_follow_go() {
    let (_dir, conn, worker_id) = seed_worker("cid-w1", "x86_64").await;
    let host = FakeHost::new("my-mac", "cashpilot");
    let svc = catalog_service("traffmonetizer");
    let mut vals = BTreeMap::new();
    vals.insert("TRAFFMONETIZER_TOKEN".to_owned(), "tok".to_owned());

    // A worker that cannot check and whose container list fails: an error, never a
    // guess (Go `:357-360`, en.json `checkFailed`).
    let transport = FakeWorkerTransport {
        legacy_error: Mutex::new(Some(WorkerClientError::failed("boom"))),
        ..FakeWorkerTransport::default()
    };
    let err = deploy(
        &conn,
        &svc,
        WorkerDeployRequest {
            worker_id,
            values: vals.clone(),
            ..WorkerDeployRequest::default()
        },
        &host,
        &transport,
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "could not check for an existing Traffmonetizer container on worker-1: boom"
    );

    // An old worker (no expected_container) with the container -> replace + update hint.
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: true,
            container: String::new(),
        }),
        ..FakeWorkerTransport::default()
    };
    let req = WorkerDeployRequest {
        worker_id,
        values: vals.clone(),
        ..WorkerDeployRequest::default()
    };
    let r = deploy(&conn, &svc, req.clone(), &host, &transport)
        .await
        .unwrap();
    assert_eq!(r.ask, ASK_REPLACE);
    assert_eq!(
        r.message,
        "Redeploy Traffmonetizer on worker-1? The existing container will be replaced, but its volumes are kept. Update CashPilot Club on worker-1 so it can confirm the exact container before replacing it."
    );

    // The worker refuses with replace_existing -> the refusal text and
    // `ask.replaceNamed` about the container a second lookup finds (Go
    // lead_workers.go:421-440), not the first lookup's answer or the refusal's.
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: false,
            container: "none".to_owned(),
        }),
        later_states: Mutex::new(vec![RemoteDeployState {
            checked: true,
            exists: true,
            container: "0123456789abcdef-second".to_owned(),
        }]),
        deploy_error: Mutex::new(Some(WorkerClientError {
            status: 409,
            code: ASK_REPLACE.to_owned(),
            message: "a container appeared".to_owned(),
            current_container: NAMED.to_owned(),
            ..WorkerClientError::default()
        })),
        ..FakeWorkerTransport::default()
    };
    let r = deploy(&conn, &svc, req, &host, &transport).await.unwrap();
    assert_eq!(r.ask, ASK_REPLACE);
    assert_eq!(r.expected_container, "0123456789abcdef-second");
    assert_eq!(
        r.message,
        "worker-1 refused the deploy (replace_existing): a container appeared\n\nRedeploy Traffmonetizer on worker-1? The existing container (0123456789ab) will be replaced, but its volumes are kept."
    );
}

/// C1: Step-up HMAC must be byte-identical to Go `workerapi.Sign` / Python `app/step_up.py`
/// (verified against an independent Python-computed fixed vector, NOT our own Rust signer).
#[test]
fn c1_step_up_hmac_matches_python_and_go_vector() {
    let mut env = BTreeMap::new();
    env.insert("B".to_owned(), "2".to_owned());
    env.insert("A".to_owned(), "1\n\"\\".to_owned());
    let mut volumes = BTreeMap::new();
    volumes.insert(
        "/srv/data".to_owned(),
        MountSpec {
            bind: "/data".to_owned(),
            mode: "rw".to_owned(),
        },
    );
    let target = step_up_deploy_target(
        "mystnode",
        "custom/myst:1",
        Some("run --flag <x> & \u{00e9} \u{1f680}"),
        &env,
        &volumes,
    );
    assert_eq!(
        target,
        "mystnode|custom/myst:1|85a6a73db85b603eb4f91bfbc183b6fc9a4cf5e18dffc40d7a72b998273bc1a7"
    );

    let approval = sign_step_up_with_nonce(
        "worker-key-xyz",
        ACTION_CUSTOM_IMAGE,
        &target,
        1_700_000_000,
        "00112233445566778899aabbccddeeff",
    )
    .unwrap();
    assert_eq!(
        approval,
        "eyJhIjoiZGVwbG95LWN1c3RvbS1pbWFnZSIsImV4cCI6MTcwMDAwMDMwMCwibiI6IjAwMTEyMjMzNDQ1NTY2Nzc4ODk5YWFiYmNjZGRlZWZmIiwidCI6Im15c3Rub2RlfGN1c3RvbS9teXN0OjF8ODVhNmE3M2RiODViNjAzZWI0ZjkxYmZiYzE4M2I2ZmM5YTRjZjVlMThkZmZjNDBkN2E3MmI5OTgyNzNiYzFhNyJ9.864102020fbb9e9c926598fdcdacde3dc0d6a4e76a42deae27b66a49a6d22eef"
    );
}

/// m1: the worker URL validator rejects IPv6 loopback, IPv4-mapped loopback,
/// user-info, query and fragment.
#[test]
fn m1_worker_url_validation() {
    for bad in [
        "http://[::1]:8086",
        "http://[::ffff:127.0.0.1]:8086",
        "http://user:pass@192.168.1.5:8086",
        "http://192.168.1.5:8086/?a=1",
        "http://192.168.1.5:8086/#frag",
    ] {
        assert!(
            valid_worker_base_url(bad).is_err(),
            "expected {bad} to be rejected"
        );
    }
    assert_eq!(
        valid_worker_base_url(" http://192.168.1.5:8086/ ").unwrap(),
        "http://192.168.1.5:8086"
    );
}

/// Plain http only to a host that cannot be on the public internet, however the host is written.
/// The list is the one of the join form. https goes everywhere, and loopback nowhere.
#[test]
fn a_worker_url_is_plain_http_only_at_home() {
    for good in [
        "http://192.168.1.5:8086",
        "http://10.0.0.5:8086",
        "http://100.100.1.5:8086",
        "http://attic.tail1234.ts.net:8086",
        "http://Attic.LOCAL.:8086",
        "http://attic:8086",
        "http://[fd00::5]:8086",
        "http://[::ffff:192.168.1.5]:8086",
        "https://worker.example.com",
        "https://8.8.8.8:8086",
        "https://[2001:4860:4860::8888]:8086",
    ] {
        assert_eq!(valid_worker_base_url(good).as_deref(), Ok(good));
    }
    let use_instead = say("go.upstream.fail.plainHTTP", &[]);
    for public in [
        "http://8.8.8.8:8086",
        "http://worker.example.com:8086",
        "HTTP://Worker.Example.COM.:8086",
        "http://100.128.1.5:8086",
        "http://134744072:8086",
        "http://[2001:4860:4860::8888]:8086",
        "http://[::ffff:8.8.8.8]:8086",
    ] {
        let refused = valid_worker_base_url(public).unwrap_err();
        assert!(refused == use_instead, "{public}: {refused}");
    }
    for own in [
        "http://localhost:8086",
        "http://LOCALHOST.:8086",
        "https://localhost.",
        "http://127.0.0.1.:8086",
        "https://[::ffff:127.0.0.1]:8086",
        "http://0.0.0.0:8086",
        "https://0.0.0.0",
        "https://[::]:8086",
    ] {
        let refused = valid_worker_base_url(own).unwrap_err();
        assert!(refused.contains("loopback"), "{own}: {refused}");
    }
    for metadata in [
        "http://169.254.169.254",
        "http://169.254.170.2",
        "http://[::ffff:169.254.169.254]",
        "http://[fd00:ec2::254]",
        "https://169.254.169.254",
    ] {
        let refused = valid_worker_base_url(metadata).unwrap_err();
        assert!(refused.contains("metadata"), "{metadata}: {refused}");
    }
}

/// m3: Hub heartbeat accepts explicit JSON nulls for scalar and list fields (200, matching Go).
#[tokio::test]
async fn m3_hub_heartbeat_accepts_null_scalars_and_lists() {
    let (_dir, conn) = open_test_db();
    let hub = Arc::new(
        HubState::new(
            Arc::new(Mutex::new(conn)),
            [8u8; 32],
            true,
            false,
            Some(Secret::new("fleet-null-test".to_owned())),
        )
        .with_test_remote_addr(lan_peer()),
    );
    let app = hub_router(hub);
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        Some("Bearer fleet-null-test"),
        Some(json!({
            "name": "worker-nulls",
            "url": null,
            "client_id": null,
            "containers": [{ "slug": "honeygain", "status": "running", "instance": null, "deployed_by": null }],
            "apps": null,
            "system_info": { "os": null, "arch": null, "features": null }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

/// m-g: Go keys the hub's rate limiter on `RemoteAddr`, which net/http always sets
/// (fleet_server.go:265-273). A request without a peer address is refused, never put in
/// a shared "unknown" bucket with every other such request.
#[tokio::test]
async fn mg_hub_refuses_a_request_without_a_peer_address() {
    let (_dir, conn) = open_test_db();
    let state = Arc::new(HubState::new(
        Arc::new(Mutex::new(conn)),
        [7u8; 32],
        true,
        false,
        None,
    ));
    let app = hub_router(state);
    let (status, body) = send_json(
        &app,
        "POST",
        "/api/workers/heartbeat",
        None,
        Some(json!({"name": "w"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"], "the client address is unknown");
}

/// m-g: `serve_hub` always attaches the peer address, so the limiter keys each client
/// by its own IP (the request reaches the fleet-key check instead of being refused).
#[tokio::test(flavor = "multi_thread")]
async fn mg_serve_hub_gives_every_request_its_peer_address() {
    let (_dir, conn) = open_test_db();
    let state = Arc::new(HubState::new(
        Arc::new(Mutex::new(conn)),
        [7u8; 32],
        true,
        false,
        None,
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    tokio::spawn(cashpilot_desktop_fleet::serve_hub(
        listener,
        Arc::clone(&state),
        cancel.clone(),
    ));
    let resp = cashpilot_desktop_fleet::protocol::http_client_builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("http://{addr}/api/workers/heartbeat"))
        .json(&json!({"name": "w"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 503);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"], "fleet key not configured");
    cancel.cancel();
}

/// Enrol worker `name` through the hub with `containers`, confirming its per-worker key.
/// Returns its id and key.
async fn enrol(app: &axum::Router, name: &str, containers: Value) -> (i64, String) {
    let body = json!({
        "name": name,
        "url": format!("http://192.168.1.80:{}", 8000 + name.len()),
        "client_id": format!("cid-{name}"),
        "containers": containers,
        "system_info": {"arch": "x86_64"},
    });
    let (st, resp) = send_json(
        app,
        "POST",
        "/api/workers/heartbeat",
        Some("Bearer shared-key"),
        Some(body.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    let key = resp["worker_key"].as_str().unwrap().to_owned();
    let (st, resp) = heartbeat(app, &key, body).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    (resp["worker_id"].as_i64().unwrap(), key)
}

async fn heartbeat(app: &axum::Router, key: &str, body: Value) -> (StatusCode, Value) {
    send_json(
        app,
        "POST",
        "/api/workers/heartbeat",
        Some(&format!("Bearer {key}")),
        Some(body),
    )
    .await
}

fn running(slug: &str) -> Value {
    json!([{"slug": slug, "status": "running", "instance": 1}])
}

fn services_of(conn: &Connection, id: i64) -> Vec<String> {
    list_fleet_devices(conn)
        .unwrap()
        .into_iter()
        .find(|d| d.id == id)
        .unwrap()
        .services
}

fn is_marked_removed(conn: &Connection, slug: &str) -> bool {
    conn.query_row(
        "SELECT count(*) FROM removed_services WHERE slug = ?1",
        [slug],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        == 1
}

fn lead_conn(dir: &TempDir) -> Connection {
    Connection::open(dir.path().join(cashpilot_store_desktop::DATABASE_NAME)).unwrap()
}

/// Copies state that counts Go's `announceDeployments` and keeps every `emitError`.
#[allow(clippy::type_complexity)]
fn counted_copies() -> (
    Arc<FleetCopies>,
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<Mutex<Vec<(String, String)>>>,
) {
    let announced = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let (a, e) = (Arc::clone(&announced), Arc::clone(&errors));
    let copies = FleetCopies::new()
        .with_announce(Arc::new(move || {
            a.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }))
        .with_emit_error(Arc::new(move |source: &str, err: &str| {
            e.lock().unwrap().push((source.to_owned(), err.to_owned()));
        }));
    (Arc::new(copies), announced, errors)
}

fn device(name: &str, kind: &str, status: &str, last_seen: &str, services: &[&str]) -> FleetDevice {
    FleetDevice {
        id: 0,
        name: name.to_owned(),
        kind: kind.to_owned(),
        endpoint: String::new(),
        os: String::new(),
        arch: String::new(),
        status: status.to_owned(),
        services: services.iter().map(|s| (*s).to_owned()).collect(),
        last_seen: last_seen.to_owned(),
        egress_ip: String::new(),
    }
}

/// F12 `afterRemoteRemove` (lead_workers.go:580-611), ported from Go's
/// `TestARemoteRemovalIsRecorded`, `TestARemoteRemovalWithACopyLeftIsNotARemoval`,
/// `TestManualFleetListingDoesNotBlockRemovalMark` (eligibility_test.go) and
/// `TestARemoteRemovalAnnouncesDeployments` (fleet_events_test.go).
#[tokio::test]
async fn f12_after_remote_remove_follows_go() {
    // The last copy, on an online worker: the worker drops it and the removal is marked.
    let (_dir, conn) = open_test_db();
    let garage = upsert_fleet_device(
        &conn,
        device("garage", "worker", "online", "", &["honeygain"]),
    )
    .unwrap();
    let (copies, announced, errors) = counted_copies();
    after_remote_remove(&conn, &copies, garage.id, "honeygain");
    assert!(is_marked_removed(&conn, "honeygain"));
    assert!(services_of(&conn, garage.id).is_empty());
    assert!(copies.is_removed(garage.id, "honeygain"));
    assert_eq!(announced.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(errors.lock().unwrap().is_empty());

    // A local copy is left: no removal.
    let (_dir, conn) = open_test_db();
    conn.execute(
        "INSERT INTO deployments(slug, container_id, name, image, status, runtime, created_at, updated_at) \
         VALUES('honeygain', 'c1', 'cashpilot-honeygain', 'img', 'running', 'existing-docker', '', '')",
        [],
    )
    .unwrap();
    let garage = upsert_fleet_device(
        &conn,
        device("garage", "worker", "online", "", &["honeygain"]),
    )
    .unwrap();
    after_remote_remove(&conn, &FleetCopies::new(), garage.id, "honeygain");
    assert!(!is_marked_removed(&conn, "honeygain"));
    assert!(copies_left(&conn, "honeygain").unwrap());

    // A manual offline listing does not count; a worker once confirmed does.
    let (_dir, conn) = open_test_db();
    upsert_fleet_device(
        &conn,
        device("phone-manual", "mobile", "offline", "", &["honeygain"]),
    )
    .unwrap();
    let garage = upsert_fleet_device(
        &conn,
        device("garage", "worker", "online", "", &["honeygain"]),
    )
    .unwrap();
    after_remote_remove(&conn, &FleetCopies::new(), garage.id, "honeygain");
    assert!(
        is_marked_removed(&conn, "honeygain"),
        "a manual listing must not block the mark"
    );

    let (_dir, conn) = open_test_db();
    let an_hour_ago = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    upsert_fleet_device(
        &conn,
        device(
            "offline-confirmed",
            "worker",
            "offline",
            &an_hour_ago,
            &["honeygain"],
        ),
    )
    .unwrap();
    let garage = upsert_fleet_device(
        &conn,
        device("garage", "worker", "online", "", &["honeygain"]),
    )
    .unwrap();
    after_remote_remove(&conn, &FleetCopies::new(), garage.id, "honeygain");
    assert!(
        !is_marked_removed(&conn, "honeygain"),
        "a confirmed offline copy blocks the mark"
    );

    // A device list that does not read marks nothing, but the window still hears of it.
    let (_dir, conn) = open_test_db();
    let garage = upsert_fleet_device(
        &conn,
        device("garage", "worker", "online", "", &["honeygain"]),
    )
    .unwrap();
    let broken = upsert_fleet_device(&conn, device("broken", "worker", "online", "", &[])).unwrap();
    conn.execute(
        "UPDATE fleet_devices SET services = 'not json' WHERE id = ?1",
        [broken.id],
    )
    .unwrap();
    let (copies, announced, errors) = counted_copies();
    after_remote_remove(&conn, &copies, garage.id, "honeygain");
    assert!(!is_marked_removed(&conn, "honeygain"));
    assert_eq!(announced.load(std::sync::atomic::Ordering::SeqCst), 1);
    let errors = errors.lock().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, "worker-command");
    assert!(
        errors[0]
            .1
            .contains("fleet device broken: its service list does not read"),
        "{errors:?}"
    );

    // A device that is gone: an error, nothing announced, nothing waits for a heartbeat.
    let (copies, announced, errors) = counted_copies();
    after_remote_remove(&conn, &copies, 9999, "honeygain");
    assert_eq!(announced.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(errors.lock().unwrap()[0].0, "worker-command");
    assert!(!copies.is_removed(9999, "honeygain"));
    assert!(drop_fleet_service(&conn, 9999, "honeygain").is_err());
}

fn services_column(conn: &Connection, id: i64) -> String {
    conn.query_row(
        "SELECT services FROM fleet_devices WHERE id = ?1",
        [id],
        |r| r.get(0),
    )
    .unwrap()
}

/// A worker row whose `services` column holds `raw`, byte for byte.
fn device_with_raw_services(conn: &Connection, name: &str, raw: &str) -> i64 {
    let d = upsert_fleet_device(conn, device(name, "worker", "online", "", &[])).unwrap();
    conn.execute(
        "UPDATE fleet_devices SET services = ?1 WHERE id = ?2",
        rusqlite::params![raw, d.id],
    )
    .unwrap();
    d.id
}

/// The `services` column as Go's store leaves it. Go's `heartbeatServices`
/// (fleet_server.go:536-554) returns nil for a worker that runs nothing, and
/// `UpsertFleetHeartbeat` (store.go:1109) stores `json.Marshal(nil)`, the text `null`.
/// Go's `MarkFleetCopy`, `DropFleetService` and strict `FleetDevices` read that as no
/// services. Every value here was produced by Go's own store
/// (`tests/vectors/gen/zz_b19e_r5_vectors_test.go`, `go_r5_services.json`).
#[test]
fn f12_services_column_reads_and_writes_as_go_store() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/go_r5_services.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(v["idle_heartbeat_services"], "null");
    let cases = v["cases"].as_array().unwrap();
    assert!(cases.iter().any(|c| c["raw"] == "null"));
    // Every path is checked for every value before the test fails, so one run shows
    // each mismatch.
    let mut wrong = Vec::new();
    for c in cases {
        let raw = c["raw"].as_str().unwrap();

        let (_dir, conn) = open_test_db();
        let id = device_with_raw_services(&conn, "w", raw);
        let got = mark_fleet_copy(&conn, id, "svc", 1, "running");
        let column = services_column(&conn, id);
        if got.is_err() != (c["mark_err"] == true) || column != c["mark_services"] {
            wrong.push(format!(
                "mark_fleet_copy {raw:?}: {got:?}, column {column:?}"
            ));
        }

        let (_dir, conn) = open_test_db();
        let id = device_with_raw_services(&conn, "w", raw);
        let got = drop_fleet_service(&conn, id, "svc");
        let column = services_column(&conn, id);
        if got.is_err() != (c["drop_err"] == true) || column != c["drop_services"] {
            wrong.push(format!(
                "drop_fleet_service {raw:?}: {got:?}, column {column:?}"
            ));
        }

        // copiesLeft reads FleetDevices strictly; the worker is online, so it counts.
        let (_dir, conn) = open_test_db();
        device_with_raw_services(&conn, "w", raw);
        let got = copies_left(&conn, "svc");
        let ok = if c["read_err"] == true {
            got.is_err()
        } else {
            let want = c["read_services"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "svc");
            got == Ok(want)
        };
        if !ok {
            wrong.push(format!("copies_left {raw:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "not as Go's store:\n{}", wrong.join("\n"));
}

/// The review's scenario: a Go database with an idle worker (`services` = `null`). Removing
/// the last copy elsewhere still marks the removal, and a first deploy to the idle worker
/// records its copy, as Go does.
#[tokio::test]
async fn f12_an_idle_go_worker_does_not_stop_removal_or_deploy() {
    let (_dir, conn) = open_test_db();
    let garage = upsert_fleet_device(
        &conn,
        device("garage", "worker", "online", "", &["honeygain"]),
    )
    .unwrap();
    let idle = device_with_raw_services(&conn, "idle", "null");
    let (copies, announced, errors) = counted_copies();
    after_remote_remove(&conn, &copies, garage.id, "honeygain");
    assert!(
        errors.lock().unwrap().is_empty(),
        "{:?}",
        errors.lock().unwrap()
    );
    assert!(is_marked_removed(&conn, "honeygain"));
    assert_eq!(announced.load(std::sync::atomic::Ordering::SeqCst), 1);

    mark_fleet_copy(&conn, idle, "honeygain", 1, "running").unwrap();
    assert_eq!(services_column(&conn, idle), r#"["honeygain"]"#);
}

/// F12 through `CommandWorkerCopy` and the hub, ported from Go's
/// `TestPreRemovalHeartbeatDoesNotCancelRemovalMark` and
/// `TestAcknowledgedWorkerDeployCountsBeforeFirstHeartbeat` (lead_workers_test.go:325-375).
#[tokio::test]
async fn f12_remote_removal_survives_a_pre_removal_heartbeat() {
    let (dir, conn) = open_test_db();
    // The lead commands use their own connection to the same database, as the hub
    // holds its own behind its lock.
    let lead = lead_conn(&dir);
    let (copies, _, errors) = counted_copies();
    let hub = Arc::new(
        HubState::new(
            Arc::new(Mutex::new(conn)),
            [5u8; 32],
            true,
            false,
            Some(Secret::new("shared-key".to_owned())),
        )
        .with_test_remote_addr(lan_peer())
        .with_fleet_copies(Arc::clone(&copies)),
    );
    let app = hub_router(Arc::clone(&hub));
    let (alpha, key_alpha) = enrol(&app, "alpha", running("traffmonetizer")).await;
    let (beta, _) = enrol(&app, "beta", running("traffmonetizer")).await;
    let transport = FakeWorkerTransport::default();
    let remove = |worker_id: i64| {
        let copies = Arc::clone(&copies);
        let (transport, lead) = (&transport, &lead);
        async move {
            command_worker_copy(
                lead,
                &copies,
                &[5u8; 32],
                false,
                true,
                worker_id,
                "traffmonetizer",
                CMD_REMOVE,
                1,
                None,
                transport,
                Utc::now(),
                CancellationToken::new(),
            )
            .await
            .unwrap()
        }
    };

    remove(alpha).await;
    assert!(!is_marked_removed(&lead, "traffmonetizer"));
    assert!(services_of(&lead, alpha).is_empty());

    // Alpha's heartbeat from before the removal arrives late, still listing the copy.
    let stale = json!({
        "name": "alpha",
        "url": "http://192.168.1.80:8005",
        "client_id": "cid-alpha",
        "containers": running("traffmonetizer"),
        "system_info": {"arch": "x86_64"},
    });
    let (st, _) = heartbeat(&app, &key_alpha, stale.clone()).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        services_of(&lead, alpha).is_empty(),
        "the stale heartbeat brought the copy back"
    );
    assert!(fleet_reports(&lead).unwrap()[&alpha].containers.is_empty());

    // Removing the last real copy, on beta, marks the removal.
    remove(beta).await;
    assert!(is_marked_removed(&lead, "traffmonetizer"));
    assert!(
        errors.lock().unwrap().is_empty(),
        "{:?}",
        errors.lock().unwrap()
    );

    // Only one heartbeat is held back: the next one is the worker's own reading again.
    let (st, _) = heartbeat(&app, &key_alpha, stale).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(services_of(&lead, alpha), vec!["traffmonetizer".to_owned()]);
}

/// A deploy and every command for the copy of a service, one after the other.
async fn everything_asked(
    conn: &Connection,
    worker_id: i64,
    transport: &FakeWorkerTransport,
) -> Vec<Result<(), String>> {
    let svc = catalog_service("honeygain");
    let login = [("HONEYGAIN_EMAIL", "me@example.test")];
    let login = login.into_iter().chain([("HONEYGAIN_PASSWORD", "typed")]);
    let req = WorkerDeployRequest {
        worker_id,
        values: login.map(|(k, v)| (k.to_owned(), v.to_owned())).collect(),
        ..WorkerDeployRequest::default()
    };
    let host = FakeHost::new("my-mac", "cashpilot");
    let deployed = deploy(conn, &svc, req, &host, transport).await;
    let mut all = vec![deployed.map(|done| assert!(done.ask.is_empty(), "{done:?}"))];
    let copies = FleetCopies::new();
    for command in [CMD_STOP, CMD_START, CMD_RESTART, CMD_REMOVE] {
        let done = command_worker_copy(
            conn,
            &copies,
            &[5u8; 32],
            false,
            true,
            worker_id,
            "honeygain",
            command,
            1,
            Some(&svc),
            transport,
            Utc::now(),
            CancellationToken::new(),
        );
        all.push(done.await.map(|_| ()));
    }
    all
}

/// A worker takes the shared key to join, and for everything else only its own. So it is asked
/// nothing before one of its heartbeats came with its own key, and nothing when this computer
/// cannot read that key any more.
#[tokio::test]
async fn a_command_goes_out_only_with_the_own_key_of_the_worker() {
    let (dir, conn) = open_test_db();
    let hub = HubState::new(
        Arc::new(Mutex::new(conn)),
        [5u8; 32],
        true,
        false,
        Some(Secret::new("shared-key".to_owned())),
    );
    let app = hub_router(Arc::new(hub.with_test_remote_addr(lan_peer())));
    let body = json!({
        "name": "attic",
        "url": "http://192.168.1.80:8081",
        "client_id": "cid-attic",
        "containers": [],
        "system_info": {"arch": "x86_64"},
    });
    let (status, said) = heartbeat(&app, "shared-key", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let id = said["worker_id"].as_i64().unwrap();
    let own = said["worker_key"].as_str().unwrap().to_owned();
    let lead = lead_conn(&dir);
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: false,
            container: "none".to_owned(),
        }),
        ..FakeWorkerTransport::default()
    };
    let refused = async |text: &str| {
        let why = say(text, &[("name", "attic"), ("minutes", "10")]);
        assert_ne!(why, text);
        let shown = worker_targets(&lead, &[5u8; 32], false, true, Utc::now()).unwrap();
        assert_eq!(shown[0].reason, why);
        for asked in everything_asked(&lead, id, &transport).await {
            assert_eq!(asked.unwrap_err(), why);
        }
        let keys = std::mem::take(&mut *transport.keys.lock().unwrap());
        assert_eq!(keys.len(), 0, "the worker was asked: {text}");
    };

    refused("go.app.lead.reason.joining").await;

    let (status, said) = heartbeat(&app, &own, body).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    for asked in everything_asked(&lead, id, &transport).await {
        asked.unwrap();
    }
    // The question before the deploy, the deploy and the four commands.
    let keys = std::mem::take(&mut *transport.keys.lock().unwrap());
    assert_eq!(keys, vec![own; 6]);

    let stored = |sealed: &str| {
        let sql = "UPDATE fleet_devices SET api_key_enc = ?1 WHERE id = ?2";
        assert_eq!(lead.execute(sql, (sealed, id)).unwrap(), 1);
    };
    stored("not sealed by this computer");
    refused("go.app.lead.reason.unreadableKey").await;
    stored("");
    refused("go.app.lead.reason.oldKey").await;
}

/// F12: a deploy a worker acknowledged counts as a copy before that worker's next
/// heartbeat (Go `MarkFleetCopy` adds the slug to its services,
/// internal/store/fleet_commands.go:207-221), and forgets a removal still waiting for a
/// heartbeat (lead_workers.go:466-467).
#[tokio::test]
async fn f12_acknowledged_deploy_counts_before_the_first_heartbeat() {
    let (dir, conn) = open_test_db();
    let copies = Arc::new(FleetCopies::new());
    let hub = Arc::new(
        HubState::new(
            Arc::new(Mutex::new(conn)),
            [5u8; 32],
            true,
            false,
            Some(Secret::new("shared-key".to_owned())),
        )
        .with_test_remote_addr(lan_peer())
        .with_fleet_copies(Arc::clone(&copies)),
    );
    let app = hub_router(Arc::clone(&hub));
    let (alpha, _) = enrol(&app, "alpha", running("traffmonetizer")).await;
    let (beta, _) = enrol(&app, "beta", json!([])).await;
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: false,
            container: "none".to_owned(),
        }),
        ..FakeWorkerTransport::default()
    };
    let host = FakeHost::new("my-mac", "cashpilot");
    let mut values = BTreeMap::new();
    values.insert("TRAFFMONETIZER_TOKEN".to_owned(), "tok".to_owned());
    let svc = catalog_service("traffmonetizer");
    let conn = lead_conn(&dir);

    // A removal from beta waits for beta's next heartbeat; a deploy to beta forgets it.
    after_remote_remove(&conn, &copies, beta, "traffmonetizer");
    assert!(copies.is_removed(beta, "traffmonetizer"));
    let r = deploy_to_worker(
        &conn,
        &copies,
        &[5u8; 32],
        false,
        true,
        &svc,
        &WorkerDeployRequest {
            worker_id: beta,
            values,
            ..WorkerDeployRequest::default()
        },
        &host,
        &transport,
        Utc::now(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(r.container_id, "abcdef1234567890");
    assert!(!copies.is_removed(beta, "traffmonetizer"));
    assert_eq!(services_of(&conn, beta), vec!["traffmonetizer".to_owned()]);

    command_worker_copy(
        &conn,
        &copies,
        &[5u8; 32],
        false,
        true,
        alpha,
        "traffmonetizer",
        CMD_REMOVE,
        1,
        None,
        &transport,
        Utc::now(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(
        !is_marked_removed(&conn, "traffmonetizer"),
        "beta's acknowledged deploy is a copy left"
    );
}

/// Go `fleet_server.go:280` wraps `r.Body` in `http.MaxBytesReader(w, r.Body, 1<<20)` and
/// decodes with `json.NewDecoder(...).Decode(&body)`:
/// - A `1 MiB + 1` byte heartbeat returns `400 {"error":"invalid heartbeat"}` (not 413).
/// - Trailing bytes after the JSON object are ignored, as `json.Decoder.Decode` does.
#[tokio::test]
async fn f14_hub_oversized_heartbeat_returns_400_json_and_ignores_trailing_bytes() {
    let (_dir, conn) = open_test_db();
    let state = Arc::new(
        HubState::new(
            Arc::new(Mutex::new(conn)),
            [7u8; 32],
            true,
            false,
            Some(Secret::new("shared-bootstrap-key".to_owned())),
        )
        .with_test_remote_addr(lan_peer()),
    );
    let app = hub_router(state);

    let send_raw = |raw: Vec<u8>| {
        let app = app.clone();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri("/api/workers/heartbeat")
                .header("authorization", "Bearer shared-bootstrap-key")
                .header("content-type", "application/json")
                .body(Body::from(raw))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            (status, val)
        }
    };

    // 1 MiB + 1 byte -> 400 {"error":"invalid heartbeat"} (not axum's plain-text 413).
    let prefix = br#"{"name":"big-worker","url":""#;
    let suffix = br#""}"#;
    let pad_len = (1 << 20) + 1 - prefix.len() - suffix.len();
    let mut oversized = Vec::with_capacity((1 << 20) + 1);
    oversized.extend_from_slice(prefix);
    oversized.resize(prefix.len() + pad_len, b'a');
    oversized.extend_from_slice(suffix);
    assert_eq!(oversized.len(), (1 << 20) + 1);

    let (status, body) = send_raw(oversized).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid heartbeat"}));

    // Trailing bytes after a valid JSON object are ignored (matching Go json.NewDecoder).
    let trailing = br#"{"name":"trailing-worker"} trailing garbage"#.to_vec();
    let (status, body) = send_raw(trailing).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
}

/// Two computers on one device id can cost the account. So a deploy stops when it cannot read
/// who else runs the service, and it does not take that for "nobody".
#[tokio::test]
async fn a_deploy_stops_when_the_other_computers_cannot_be_read() {
    let (_dir, conn, worker_id) = seed_worker("cid-w1", "x86_64").await;
    let transport = FakeWorkerTransport {
        state: Mutex::new(RemoteDeployState {
            checked: true,
            exists: false,
            container: "none".to_owned(),
        }),
        ..FakeWorkerTransport::default()
    };
    let host = FakeHost::new("my-mac", "cashpilot");
    conn.execute_batch("ALTER TABLE deployments RENAME TO away")
        .unwrap();
    let request = WorkerDeployRequest {
        worker_id,
        values: BTreeMap::from([(
            "EARNAPP_UUID".to_owned(),
            "sdk-node-0123456789abcdef0123456789abcdef".to_owned(),
        )]),
        ..WorkerDeployRequest::default()
    };
    let service = catalog_service("earnapp");
    let refused = deploy(&conn, &service, request.clone(), &host, &transport).await;
    let refused = refused.unwrap_err();
    assert!(refused.contains("deployments"), "{refused}");
    assert!(transport.deployed.lock().unwrap().is_empty());

    conn.execute_batch("ALTER TABLE away RENAME TO deployments")
        .unwrap();
    deploy(&conn, &service, request, &host, &transport)
        .await
        .unwrap();
    assert_eq!(transport.deployed.lock().unwrap().len(), 1);
}

/// The window runs the commands on its runtime, so they must be able to change threads.
#[test]
fn the_commands_can_run_on_any_thread() {
    fn can_move<T: Send>(_: impl Fn(&'static cashpilot_desktop_app::DesktopApp) -> T) {}
    can_move(|app| async move {
        let copies = FleetCopies::new();
        let transport = FakeWorkerTransport::default();
        let (now, cancel) = (Utc::now(), CancellationToken::new());
        let host = FakeHost::new("my-mac", "cashpilot");
        let service = LeadServiceMeta::default();
        let request = WorkerDeployRequest::default();
        let _ = deploy_to_worker(
            app,
            &copies,
            &[0; 32],
            false,
            true,
            &service,
            &request,
            &host,
            &transport,
            now,
            cancel.clone(),
        )
        .await;
        let _ = command_worker_copy(
            app, &copies, &[0; 32], false, true, 1, "", CMD_STOP, 1, None, &transport, now, cancel,
        )
        .await;
    });
}

#[test]
fn earlier_desktop_report_keeps_copies_before_the_first_heartbeat() {
    let (_dir, conn) = open_test_db();
    let id = device_with_raw_services(&conn, "w", "null");
    // Desktop 2.3.0 Store.MarkFleetCopy on a worker with no previous report.
    let row = r#"{"clientId":"","containers":[{"slug":"fixture-a","status":"stopped","instance":1,"managed":true}],"features":null}"#;
    let save = |raw: &str| {
        conn.execute(
            "UPDATE fleet_devices SET report=?1 WHERE id=?2",
            rusqlite::params![raw, id],
        )
        .unwrap();
    };
    save(row);
    let reports = fleet_reports(&conn).unwrap();
    let report = reports
        .get(&id)
        .expect("the worker's report must stay visible");
    assert!(report.features.is_empty());
    assert_eq!(report.containers[0].status, "stopped");
    mark_fleet_copy(&conn, id, "fixture-a", 1, "running").unwrap();
    assert_eq!(
        fleet_reports(&conn).unwrap()[&id].containers[0].status,
        "running"
    );

    save(r#"{"containers":null,"features":["a"]}"#);
    let reports = fleet_reports(&conn).unwrap();
    assert!(reports[&id].containers.is_empty());
    assert_eq!(reports[&id].features, ["a"]);
    save(r#"{"containers":false}"#);
    assert!(!fleet_reports(&conn).unwrap().contains_key(&id));
}
