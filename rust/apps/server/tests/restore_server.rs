//! Integration tests for server-side restore (`POST /api/restore/upload`, `POST /api/restore`,
//! `Job::RestoreSweep`, `StartupStep::RestoreSweep`), ported from `tests/test_restore_from_ui.py`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, header},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cashpilot_backup::{SealTarget, seal};
use cashpilot_config::secrets::Secret;
use cashpilot_server::{
    identities_routes,
    restore_uploads::RestoreUploads,
    router::{ServerRouterConfig, build_routers},
};
use cashpilot_server_auth::{AuthState, BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use ring::hmac;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tower::ServiceExt;

const PASSPHRASE: &str = "correct horse battery staple";
const OWNER_PASSWORD: &str = "OwnerSecretPassphrase!42";
const WORKER_KEY_A: &str = "wk-restore-test-key-alpha-0001";
const WORKER_KEY_B: &str = "wk-restore-test-key-bravo-0002";
const CLIENT_A: &str = "client-a";
const CLIENT_B: &str = "client-b";
const ADMIN_API_KEY: &str = "admin-api-key-restore-test-001";

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn make_bundle(slug: &str, made_on: Option<&str>, passphrase: Option<&str>) -> Vec<u8> {
    let mut meta = Map::new();
    meta.insert("slug".into(), Value::String(slug.to_owned()));
    if let Some(w) = made_on {
        meta.insert("worker".into(), Value::String(w.to_owned()));
    }
    meta.insert("targets".into(), json!(["/var/lib/mysterium-node"]));
    let payload = b"synthetic-tar-payload-for-restore-test";
    match passphrase {
        Some(p) => seal(payload, SealTarget::Passphrase(p), meta).unwrap(),
        None => {
            let (_priv_k, pub_hex) = cashpilot_backup::generate_recipient_keypair().unwrap();
            seal(payload, SealTarget::RecipientPublicKeyHex(&pub_hex), meta).unwrap()
        }
    }
}

/// Verify an approval token identically to `app/step_up.py:check`.
fn verify_approval(worker_key: &str, token: &str, expected_action: &str, expected_target: &str) {
    let (body_b64, mac_hex) = token.split_once('.').expect("token has dot");
    let outer = hmac::Key::new(hmac::HMAC_SHA256, worker_key.as_bytes());
    let derived = hmac::sign(&outer, b"cashpilot-step-up-v1");
    let key = hmac::Key::new(hmac::HMAC_SHA256, derived.as_ref());
    let expected_mac = hex::encode(hmac::sign(&key, body_b64.as_bytes()).as_ref());
    assert_eq!(mac_hex, expected_mac, "approval HMAC mismatch");
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body_b64)
        .expect("valid base64url");
    let claims: Value = serde_json::from_slice(&raw).expect("valid JSON");
    assert_eq!(claims["a"], expected_action);
    assert_eq!(claims["t"], expected_target);
}

#[derive(Clone)]
struct FakeWorkerCall {
    path: String,
    auth: Option<String>,
    lang: Option<String>,
    body: Value,
}

#[derive(Clone)]
enum FakeWorkerBehavior {
    Ok {
        state_id: Option<String>,
        files: u64,
        started: bool,
    },
    Error {
        status: StatusCode,
        body: Value,
    },
    RawError {
        status: StatusCode,
        raw: String,
    },
    Redirect {
        location: String,
    },
    DelayThenOk {
        delay: Duration,
        notify: Arc<tokio::sync::Notify>,
        state_id: Option<String>,
    },
}

#[derive(Clone)]
struct FakeWorkerState {
    calls: Arc<Mutex<Vec<FakeWorkerCall>>>,
    behavior: Arc<Mutex<FakeWorkerBehavior>>,
}

fn local_private_ip() -> std::net::IpAddr {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    sock.connect("192.0.2.1:9").unwrap();
    sock.local_addr().unwrap().ip()
}

async fn start_fake_http_worker(behavior: FakeWorkerBehavior) -> (String, FakeWorkerState) {
    let state = FakeWorkerState {
        calls: Arc::new(Mutex::new(Vec::new())),
        behavior: Arc::new(Mutex::new(behavior)),
    };
    let app = Router::new()
        .route(
            "/api/containers/{slug}/restore",
            post(
                |State(st): State<FakeWorkerState>,
                 headers: HeaderMap,
                 uri: axum::http::Uri,
                 Json(body): Json<Value>| async move {
                    st.calls.lock().unwrap().push(FakeWorkerCall {
                        path: uri.path().to_owned(),
                        auth: headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned),
                        lang: headers
                            .get(header::ACCEPT_LANGUAGE)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned),
                        body,
                    });
                    let beh = st.behavior.lock().unwrap().clone();
                    match beh {
                        FakeWorkerBehavior::Ok {
                            state_id,
                            files,
                            started,
                        } => (
                            StatusCode::OK,
                            Json(json!({
                                "status": "restored",
                                "container_id": "cid-restored-1",
                                "files": files,
                                "targets": ["/var/lib/mysterium-node"],
                                "started": started,
                                "state_id": state_id,
                            })),
                        )
                            .into_response(),
                        FakeWorkerBehavior::Error { status, body } => {
                            (status, Json(body)).into_response()
                        }
                        FakeWorkerBehavior::RawError { status, raw } => {
                            (status, raw).into_response()
                        }
                        FakeWorkerBehavior::Redirect { location } => {
                            (StatusCode::FOUND, [(header::LOCATION, location)], "").into_response()
                        }
                        FakeWorkerBehavior::DelayThenOk {
                            delay,
                            notify,
                            state_id,
                        } => {
                            notify.notify_waiters();
                            tokio::time::sleep(delay).await;
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "status": "restored",
                                    "container_id": "cid-restored-delayed",
                                    "files": 3,
                                    "targets": ["/var/lib/mysterium-node"],
                                    "started": true,
                                    "state_id": state_id,
                                })),
                            )
                                .into_response()
                        }
                    }
                },
            ),
        )
        .with_state(state.clone());

    use axum::response::IntoResponse;
    let ip = local_private_ip();
    let listener = TcpListener::bind((ip, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{ip}:{}", addr.port()), state)
}

struct TestEnv {
    _dir: tempfile::TempDir,
    data_dir: PathBuf,
    store: Arc<ServerStore>,
    app: Router,
    restore_sweep: cashpilot_server_jobs::RestoreSweepHook,
    owner_cookie: String,
    owner2_cookie: String,
    writer_cookie: String,
    viewer_cookie: String,
}

async fn setup_env(worker_a_url: &str, worker_b_url: &str) -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let (store, _) = ServerStore::open(
        &data_dir,
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .unwrap();
    let store = Arc::new(store);
    let pw_hash = hash_password(OWNER_PASSWORD).unwrap();
    let key_a_enc = store.fernet().encrypt_value(WORKER_KEY_A).unwrap();
    let key_b_enc = store.fernet().encrypt_value(WORKER_KEY_B).unwrap();
    let si = json!({"features": ["instances", "state_backup", "state_restore", "isolation_default", "fence_gated"], "containers_listed": true}).to_string();

    store.with_connection(|c| {
        c.execute(
            "INSERT INTO users (id, username, password, role) VALUES (1, 'owner1', ?1, 'owner')",
            rusqlite::params![pw_hash],
        )
        .unwrap();
        c.execute(
            "INSERT INTO users (id, username, password, role) VALUES (2, 'owner2', ?1, 'owner')",
            rusqlite::params![pw_hash],
        )
        .unwrap();
        c.execute(
            "INSERT INTO users (id, username, password, role) VALUES (3, 'writer1', ?1, 'writer')",
            rusqlite::params![pw_hash],
        )
        .unwrap();
        c.execute(
            "INSERT INTO users (id, username, password, role) VALUES (4, 'viewer1', ?1, 'viewer')",
            rusqlite::params![pw_hash],
        )
        .unwrap();
        c.execute(
            "INSERT INTO workers (id, client_id, name, url, status, containers, system_info, api_key_enc, key_confirmed, last_heartbeat) \
             VALUES (1, ?1, 'box-a', ?2, 'online', '[]', ?3, ?4, 1, datetime('now'))",
            rusqlite::params![CLIENT_A, worker_a_url, si, key_a_enc],
        )
        .unwrap();
        c.execute(
            "INSERT INTO workers (id, client_id, name, url, status, containers, system_info, api_key_enc, key_confirmed, last_heartbeat) \
             VALUES (2, ?1, 'box-b', ?2, 'online', '[]', ?3, ?4, 1, datetime('now'))",
            rusqlite::params![CLIENT_B, worker_b_url, si, key_b_enc],
        )
        .unwrap();
    });

    let routers = build_routers(ServerRouterConfig {
        store: Arc::clone(&store),
        secret_key: Secret::new("0123456789abcdef0123456789abcdef".to_owned()),
        bearer: BearerKeys {
            admin: Some(Secret::new(ADMIN_API_KEY.to_owned())),
            readonly: None,
            fleet: None,
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: vec![],
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    let mk_cookie = |uid: i64, user: &str, role: Role| {
        let tok = routers.auth.sessions.create_token(uid, user, role);
        format!("cashpilot_session={tok}")
    };

    TestEnv {
        _dir: dir,
        data_dir,
        store,
        app: routers.ui,
        restore_sweep: routers.restore_sweep,
        owner_cookie: mk_cookie(1, "owner1", Role::Owner),
        owner2_cookie: mk_cookie(2, "owner2", Role::Owner),
        writer_cookie: mk_cookie(3, "writer1", Role::Writer),
        viewer_cookie: mk_cookie(4, "viewer1", Role::Viewer),
    }
}

/// Waits until no upload is left on disk; false when one is still there after 30 seconds.
async fn uploads_gone(data_dir: &Path) -> bool {
    for _ in 0..600 {
        if uploads_on_disk(data_dir).is_empty() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

fn uploads_on_disk(data_dir: &Path) -> Vec<String> {
    let dir = data_dir.join("restore-uploads");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

fn audit_pairs(store: &ServerStore) -> Vec<(String, String, String)> {
    store.with_connection(|c| {
        let mut stmt = c
            .prepare("SELECT action, outcome, COALESCE(detail, '') FROM audit_events ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    })
}

fn backup_sources(store: &ServerStore, sha: &str) -> Vec<(i64, String, String)> {
    store.with_connection(|c| {
        let mut stmt = c
            .prepare(
                "SELECT worker_id, source, COALESCE(name, ''), value_encrypted \
                 FROM device_identities WHERE kind = 'backup' ORDER BY id",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .unwrap()
        .filter_map(Result::ok)
        .filter(|(_, _, _, enc)| store.fernet().decrypt_value(enc).ok().as_deref() == Some(sha))
        .map(|(w, s, n, _)| (w, s, n))
        .collect()
    })
}

async fn post_upload(
    app: &Router,
    cookie: &str,
    bundle: Vec<u8>,
    lang: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::ORIGIN, "http://localhost");
    if !cookie.is_empty() {
        builder = builder.header(header::COOKIE, cookie);
    }
    if let Some(l) = lang {
        builder = builder.header(header::ACCEPT_LANGUAGE, l);
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::from(bundle)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn post_restore(
    app: &Router,
    cookie: &str,
    body: Value,
    lang: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri("/api/restore")
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "http://localhost");
    if !cookie.is_empty() {
        builder = builder.header(header::COOKIE, cookie);
    }
    if let Some(l) = lang {
        builder = builder.header(header::ACCEPT_LANGUAGE, l);
    }
    let resp = app
        .clone()
        .oneshot(
            builder
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn upload_stores_privately_and_enforces_roles_and_validation() {
    let (wa_url, _wa) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("sa".into()),
        files: 2,
        started: true,
    })
    .await;
    let (wb_url, _wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("sb".into()),
        files: 2,
        started: true,
    })
    .await;
    let env = setup_env(&wa_url, &wb_url).await;
    let bundle = make_bundle("mysterium", Some("box-a"), Some(PASSPHRASE));

    // Viewer, writer, anonymous, and API key cannot upload.
    assert_eq!(
        post_upload(&env.app, "", bundle.clone(), None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_upload(&env.app, &env.viewer_cookie, bundle.clone(), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_upload(&env.app, &env.writer_cookie, bundle.clone(), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let api_req = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_API_KEY}"))
        .body(Body::from(bundle.clone()))
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(api_req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert!(uploads_on_disk(&env.data_dir).is_empty());

    // Key-sealed, storj, and junk are refused without keeping files.
    let (st, j) = post_upload(
        &env.app,
        &env.owner_cookie,
        make_bundle("mysterium", None, None),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(j["detail"].as_str().unwrap().contains("command line"));
    assert!(uploads_on_disk(&env.data_dir).is_empty());

    // Both keep state in a folder of the host. sia-hostd also holds a wallet.
    for slug in ["storj", "sia-hostd"] {
        let bundle = make_bundle(slug, None, Some(PASSPHRASE));
        let (st, j) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{slug}: {j}");
        assert!(
            j["detail"].as_str().unwrap().contains("command line"),
            "{slug}: {j}"
        );
        assert!(uploads_on_disk(&env.data_dir).is_empty());
    }

    let (st, _) = post_upload(&env.app, &env.owner_cookie, b"not a bundle".to_vec(), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(uploads_on_disk(&env.data_dir).is_empty());

    // Valid upload writes 0600 file inside 0700 folder.
    let (st, preview) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    assert_eq!(preview["slug"], "mysterium");
    assert_eq!(preview["container"], "cashpilot-mysterium");
    assert_eq!(preview["known"], false);
    let files = uploads_on_disk(&env.data_dir);
    assert_eq!(files.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::symlink_metadata(env.data_dir.join("restore-uploads"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode =
            std::fs::symlink_metadata(env.data_dir.join("restore-uploads").join(&files[0]))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // 4 uploads max: 2nd, 3rd, 4th succeed; 5th returns 429.
    for _ in 0..3 {
        assert_eq!(
            post_upload(&env.app, &env.owner_cookie, bundle.clone(), None)
                .await
                .0,
            StatusCode::OK
        );
    }
    assert_eq!(
        post_upload(&env.app, &env.owner_cookie, bundle, None)
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn restore_full_validation_order_and_happy_path() {
    let (wa_url, wa) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("vol-sa".into()),
        files: 2,
        started: true,
    })
    .await;
    let (wb_url, _wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("vol-sb".into()),
        files: 2,
        started: true,
    })
    .await;
    let env = setup_env(&wa_url, &wb_url).await;
    let bundle = make_bundle("mysterium", Some("box-a"), Some(PASSPHRASE));
    let digest = sha256_hex(&bundle);

    let (st, upload) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
    assert_eq!(st, StatusCode::OK);
    let uid = upload["upload_id"].as_str().unwrap().to_owned();

    // Another owner gets 404.
    assert_eq!(
        post_restore(
            &env.app,
            &env.owner2_cookie,
            json!({"upload_id": uid, "worker_id": 1}),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    // Non-int worker_id -> 400 (and localized in Spanish).
    let (st, j) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({"upload_id": uid, "worker_id": true}),
        Some("es"),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{j}");
    assert!(!j["detail"].as_str().unwrap().contains("worker_id must be"));

    // Plain HTTP worker requires allow_plain_http: true.
    let (st, j) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({"upload_id": uid, "worker_id": 1, "confirm_name": "Mysterium", "passphrase": PASSPHRASE, "step_up_password": OWNER_PASSWORD}),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(j["detail"]["error"], "restore_plain_http");

    // Unknown file without confirm_name -> 400 restore_confirm_required.
    let (st, j) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({"upload_id": uid, "worker_id": 1, "allow_plain_http": true, "passphrase": PASSPHRASE, "step_up_password": OWNER_PASSWORD}),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(j["detail"]["error"], "restore_confirm_required");

    // Missing passphrase -> 400.
    let (st, _) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({"upload_id": uid, "worker_id": 1, "allow_plain_http": true, "confirm_name": "Mysterium"}),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Missing step_up_password -> 403 step_up_required, file still kept.
    let (st, j) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({"upload_id": uid, "worker_id": 1, "allow_plain_http": true, "confirm_name": "Mysterium", "passphrase": PASSPHRASE}),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(j["detail"]["error"], "step_up_required");
    assert_eq!(uploads_on_disk(&env.data_dir).len(), 1);

    // Wrong password -> 403 step_up_failed, file still kept, audited once by step-up.
    let (st, j) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({"upload_id": uid, "worker_id": 1, "allow_plain_http": true, "confirm_name": "Mysterium", "passphrase": PASSPHRASE, "step_up_password": "wrong"}),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(j["detail"]["error"], "step_up_failed");
    assert_eq!(uploads_on_disk(&env.data_dir).len(), 1);
    assert!(wa.calls.lock().unwrap().is_empty());

    // Valid restore succeeds!
    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({"upload_id": uid, "worker_id": 1, "allow_plain_http": true, "confirm_name": "Mysterium", "passphrase": PASSPHRASE, "step_up_password": OWNER_PASSWORD}),
        Some("en"),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(resp["status"], "restored");
    assert_eq!(resp["service"], "MystNodes");
    assert_eq!(resp["worker"], "box-a");
    assert_eq!(resp["files"], 2);
    assert_eq!(resp["started"], true);

    // Verify worker call contract.
    let calls = wa.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path, "/api/containers/mysterium/restore");
    assert_eq!(
        calls[0].auth.as_deref(),
        Some(&format!("Bearer {WORKER_KEY_A}")[..])
    );
    assert_eq!(calls[0].lang.as_deref(), Some("en"));
    assert_eq!(calls[0].body["passphrase"], PASSPHRASE);
    assert!(calls[0].body.get("step_up_password").is_none());
    let decoded = STANDARD
        .decode(calls[0].body["bundle_b64"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, bundle);
    verify_approval(
        WORKER_KEY_A,
        calls[0].body["approval"].as_str().unwrap(),
        "restore-backup",
        &format!("mysterium|{CLIENT_A}|{digest}"),
    );

    // File deleted, ledger settled to 'restore' with state_id, audit recorded, passphrase never in DB.
    assert!(uploads_on_disk(&env.data_dir).is_empty());
    let rows = backup_sources(&env.store, &digest);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, 1);
    assert_eq!(rows[0].1, "restore");
    assert!(
        rows[0].2.contains("state:1:vol-sa"),
        "got name: {}",
        rows[0].2
    );
    let audits = audit_pairs(&env.store);
    assert!(
        audits
            .iter()
            .any(|(a, o, d)| a == "restore" && o == "restored" && d.contains("plain HTTP"))
    );
    let db_bytes = std::fs::read(env.data_dir.join("cashpilot.db")).unwrap();
    assert!(
        !db_bytes
            .windows(PASSPHRASE.len())
            .any(|w| w == PASSPHRASE.as_bytes()),
        "passphrase must never appear in database"
    );
}

#[tokio::test]
async fn unsupported_worker_refusal_clears_pending_and_deletes_file() {
    for (status, body) in [
        (StatusCode::NOT_FOUND, json!({"detail": "Not Found"})),
        (
            StatusCode::NOT_IMPLEMENTED,
            json!({"detail": "Restore is not implemented on this worker yet.", "restored": false}),
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"detail": "Docker unreachable. Undone.", "restored": false}),
        ),
    ] {
        let (wa_url, _wa) =
            start_fake_http_worker(FakeWorkerBehavior::Error { status, body }).await;
        let (wb_url, _wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
            state_id: None,
            files: 1,
            started: true,
        })
        .await;
        let env = setup_env(&wa_url, &wb_url).await;
        let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
        let digest = sha256_hex(&bundle);

        let (_, upload) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
        let (st, resp) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": upload["upload_id"],
                "worker_id": 1,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(st, status, "{resp}");
        assert!(
            resp["detail"].as_str().is_some_and(|s| !s.is_empty()),
            "{resp}"
        );
        assert!(uploads_on_disk(&env.data_dir).is_empty());
        assert!(
            backup_sources(&env.store, &digest).is_empty(),
            "refusal must not leave pending row"
        );
        assert!(
            audit_pairs(&env.store)
                .iter()
                .any(|(a, o, _)| a == "restore" && o == "failed")
        );
    }
}

#[tokio::test]
async fn gateway_error_or_left_keeps_pending_and_blocks_other_box() {
    let redirect_hits: Arc<Mutex<Vec<String>>> = Default::default();
    let rh = Arc::clone(&redirect_hits);
    let redirect_app = Router::new().fallback(move |uri: axum::http::Uri| {
        let rh = Arc::clone(&rh);
        async move {
            rh.lock().unwrap().push(uri.to_string());
            (StatusCode::OK, Json(json!({"status": "restored"})))
        }
    });
    let ip = local_private_ip();
    let redirect_listener = TcpListener::bind((ip, 0)).await.unwrap();
    let redirect_addr = redirect_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(redirect_listener, redirect_app).await;
    });
    let redirect_target = format!("http://{ip}:{}/capture", redirect_addr.port());

    for beh in [
        FakeWorkerBehavior::RawError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            raw: "gateway 503".into(),
        },
        FakeWorkerBehavior::Error {
            status: StatusCode::CONFLICT,
            body: json!({"detail": "Could not remove volume", "left": ["mysterium-data"]}),
        },
        FakeWorkerBehavior::RawError {
            status: StatusCode::OK,
            raw: "<html><body>login page</body></html>".into(),
        },
        FakeWorkerBehavior::RawError {
            status: StatusCode::OK,
            raw: String::new(),
        },
        FakeWorkerBehavior::Redirect {
            location: redirect_target,
        },
    ] {
        let (wa_url, _wa) = start_fake_http_worker(beh).await;
        let (wb_url, wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
            state_id: Some("sb".into()),
            files: 2,
            started: true,
        })
        .await;
        let env = setup_env(&wa_url, &wb_url).await;
        let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
        let digest = sha256_hex(&bundle);

        let (_, upload) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
        let (st, _) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": upload["upload_id"],
                "worker_id": 1,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert!(st.is_client_error() || st.is_server_error());
        let rows = backup_sources(&env.store, &digest);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, "pending");

        // Uploading again shows box-a holds the identity and refuses box-b.
        let (_, upload2) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
        assert_eq!(upload2["live_on"], json!(["box-a"]));
        let (st2, resp2) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": upload2["upload_id"],
                "worker_id": 2,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(st2, StatusCode::CONFLICT);
        assert!(resp2["detail"].as_str().unwrap().contains("box-a"));
        assert!(wb.calls.lock().unwrap().is_empty());
    }
    assert!(
        redirect_hits.lock().unwrap().is_empty(),
        "restore must never follow a redirect with archive/passphrase"
    );
}

#[tokio::test]
async fn concurrent_restore_refused_and_client_disconnect_still_settles() {
    let worker_reached = Arc::new(tokio::sync::Notify::new());
    let (wa_url, _wa) = start_fake_http_worker(FakeWorkerBehavior::DelayThenOk {
        delay: Duration::from_millis(300),
        notify: Arc::clone(&worker_reached),
        state_id: Some("vol-detached".into()),
    })
    .await;
    let (wb_url, _wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: None,
        files: 1,
        started: true,
    })
    .await;
    let env = setup_env(&wa_url, &wb_url).await;
    let b1 = make_bundle("mysterium", None, Some(PASSPHRASE));
    let b2 = make_bundle("mysterium", None, Some(PASSPHRASE));
    let digest1 = sha256_hex(&b1);

    let (_, u1) = post_upload(&env.app, &env.owner_cookie, b1, None).await;
    let (_, u2) = post_upload(&env.app, &env.owner_cookie, b2, None).await;

    // Start first restore in a task, wait until worker is called, check concurrent 409,
    // then ABORT the client task to simulate a mid-restore browser disconnect!
    let app1 = env.app.clone();
    let cookie1 = env.owner_cookie.clone();
    let uid1 = u1["upload_id"].as_str().unwrap().to_owned();
    let first_task = tokio::spawn(async move {
        post_restore(
            &app1,
            &cookie1,
            json!({
                "upload_id": uid1,
                "worker_id": 1,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await
    });

    tokio::time::timeout(Duration::from_secs(5), worker_reached.notified())
        .await
        .expect("worker was not reached within 5s");

    // Second restore while first is in flight -> 409.
    let (st2, resp2) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": u2["upload_id"],
            "worker_id": 2,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st2, StatusCode::CONFLICT, "{resp2}");
    assert!(
        resp2["detail"]
            .as_str()
            .unwrap()
            .contains("already being restored")
    );

    // Simulate client disconnect right after worker was called.
    first_task.abort();
    let _ = first_task.await;

    // Wait for detached task to finish settling the restore.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rows = backup_sources(&env.store, &digest1);
        if rows.iter().any(|(_, s, _)| s == "restore") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "detached restore did not settle"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(
        audit_pairs(&env.store)
            .iter()
            .any(|(a, o, _)| a == "restore" && o == "restored")
    );
    // First upload file is gone (second upload still waiting).
    let remaining = uploads_on_disk(&env.data_dir);
    assert_eq!(remaining.len(), 1);
    assert_ne!(remaining[0], u1["upload_id"].as_str().unwrap());
}

#[tokio::test]
async fn modified_file_on_disk_is_refused_and_deleted() {
    let (wa_url, wa) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: None,
        files: 1,
        started: true,
    })
    .await;
    let env = setup_env(&wa_url, &wa_url).await;
    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    let (_, upload) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
    let uid = upload["upload_id"].as_str().unwrap();
    let file_path = env.data_dir.join("restore-uploads").join(uid);
    let mut bytes = std::fs::read(&file_path).unwrap();
    bytes.push(b'X');
    std::fs::write(&file_path, bytes).unwrap();

    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": uid,
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(resp["detail"].as_str().unwrap().contains("changed on disk"));
    assert!(wa.calls.lock().unwrap().is_empty());
    assert!(uploads_on_disk(&env.data_dir).is_empty());
}

#[tokio::test]
async fn sweep_deletes_orphans_without_following_symlinks_and_timer_expires_uploads() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let uploads = Arc::new(
        RestoreUploads::new(Some(data_dir.clone()), None).with_limits(
            Duration::from_secs(5),
            Duration::from_millis(50),
            65 * 1024 * 1024,
            Duration::from_millis(150),
        ),
    );
    let (store, _) = ServerStore::open(
        &data_dir,
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .unwrap();
    let store = Arc::new(store);
    let auth = Arc::new(
        AuthState::new(
            Arc::clone(&store),
            Secret::new("0123456789abcdef0123456789abcdef".to_owned()),
            BearerKeys::default(),
            0.0,
            SecureCookiePolicy::Never,
            false,
        )
        .unwrap(),
    );
    let app = identities_routes::routes_with_uploads(
        Arc::clone(&store),
        auth,
        None,
        Arc::clone(&uploads),
    );

    // Plant an orphan file and a symlink pointing outside the folder.
    let uploads_dir = data_dir.join("restore-uploads");
    cashpilot_backup::create_private_dir(&uploads_dir).unwrap();
    std::fs::write(uploads_dir.join("orphan-from-crash"), b"stale").unwrap();
    let outside_secret = data_dir.join("outside-secret.txt");
    std::fs::write(&outside_secret, b"keep-me").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_secret, uploads_dir.join("escape-link")).unwrap();

    uploads.sweep();
    assert!(!uploads_dir.join("orphan-from-crash").exists());
    #[cfg(unix)]
    assert!(!uploads_dir.join("escape-link").exists());
    assert_eq!(std::fs::read(&outside_secret).unwrap(), b"keep-me");

    // Upload expires automatically via its TTL timer without any sweep or request.
    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .body(Body::from(bundle.clone()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(uploads_on_disk(&data_dir).len(), 1);

    assert!(
        uploads_gone(&data_dir).await,
        "TTL timer must delete unused upload"
    );

    // Idle timeout (408) removes partial file and frees slot.
    struct StallBody {
        rx: tokio::sync::mpsc::Receiver<Result<hyper::body::Frame<Bytes>, axum::Error>>,
    }
    impl hyper::body::Body for StallBody {
        type Data = Bytes;
        type Error = axum::Error;
        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
            self.rx.poll_recv(cx)
        }
    }
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tx.send(Ok(hyper::body::Frame::data(Bytes::from_static(&[
        0, 0, 0, 10,
    ]))))
    .await
    .unwrap();
    let stall_req = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .body(Body::new(StallBody { rx }))
        .unwrap();
    let stall_resp = app.clone().oneshot(stall_req).await.unwrap();
    assert_eq!(stall_resp.status(), StatusCode::REQUEST_TIMEOUT);
    drop(tx);
    assert!(
        uploads_on_disk(&data_dir).is_empty(),
        "stalled upload must not keep partial file"
    );

    // Aborted upload mid-stream removes partial file and frees slot.
    let (tx2, rx2) = tokio::sync::mpsc::channel(1);
    tx2.send(Ok(hyper::body::Frame::data(Bytes::from_static(&[
        0, 0, 0, 10,
    ]))))
    .await
    .unwrap();
    let cut_req = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .body(Body::new(StallBody { rx: rx2 }))
        .unwrap();
    let cut_task = tokio::spawn(async move { app.oneshot(cut_req).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    cut_task.abort();
    let _ = cut_task.await;
    drop(tx2);
    assert!(
        uploads_on_disk(&data_dir).is_empty(),
        "aborted upload must not keep partial file"
    );
}

#[tokio::test]
async fn restore_over_real_tls_worker_needs_no_allow_plain_http() {
    if std::env::var_os("CASHPILOT_TEST_RESTORE_TLS_CHILD").is_none() {
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let ca_cert = ca_params.self_signed(&ca_key).unwrap();

        let ip = local_private_ip();
        let mut srv_params = rcgen::CertificateParams::new(vec![ip.to_string()]).unwrap();
        srv_params
            .subject_alt_names
            .push(rcgen::SanType::IpAddress(ip));
        let srv_key = rcgen::KeyPair::generate().unwrap();
        let srv_cert = srv_params.signed_by(&srv_key, &ca_cert, &ca_key).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let ca_path = dir.path().join("ca.pem");
        let srv_cert_path = dir.path().join("srv.der");
        let srv_key_path = dir.path().join("srv.key.der");
        std::fs::write(&ca_path, ca_cert.pem()).unwrap();
        std::fs::write(&srv_cert_path, srv_cert.der().as_ref()).unwrap();
        std::fs::write(&srv_key_path, srv_key.serialize_der()).unwrap();

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env("CASHPILOT_TEST_RESTORE_TLS_CHILD", "1")
            .env("SSL_CERT_FILE", &ca_path)
            .env("CASHPILOT_TEST_SRV_CERT", &srv_cert_path)
            .env("CASHPILOT_TEST_SRV_KEY", &srv_key_path)
            .args([
                "--exact",
                "restore_over_real_tls_worker_needs_no_allow_plain_http",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "TLS child test failed: {status}");
        return;
    }

    let srv_cert_der = std::fs::read(std::env::var("CASHPILOT_TEST_SRV_CERT").unwrap()).unwrap();
    let srv_key_der = std::fs::read(std::env::var("CASHPILOT_TEST_SRV_KEY").unwrap()).unwrap();

    #[allow(deprecated)]
    let tls_cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![rustls_pki_types::CertificateDer::from(srv_cert_der)],
        rustls_pki_types::PrivateKeyDer::try_from(srv_key_der).unwrap(),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls_cfg));

    let calls: Arc<Mutex<Vec<Value>>> = Default::default();
    let calls_srv = Arc::clone(&calls);
    let ip = local_private_ip();
    let listener = TcpListener::bind((ip, 0)).await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let worker_app = Router::new().route(
            "/api/containers/{slug}/restore",
            post(move |Json(body): Json<Value>| {
                let c = Arc::clone(&calls_srv);
                async move {
                    c.lock().unwrap().push(body);
                    Json(json!({
                        "status": "restored",
                        "container_id": "cid-tls-1",
                        "files": 4,
                        "targets": ["/var/lib/mysterium-node"],
                        "started": true,
                        "state_id": "vol-tls",
                    }))
                }
            }),
        );
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let app = worker_app.clone();
            tokio::spawn(async move {
                if let Ok(tls_stream) = acceptor.accept(stream).await {
                    let io = hyper_util::rt::TokioIo::new(tls_stream);
                    let svc = hyper_util::service::TowerToHyperService::new(app);
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, svc)
                        .await;
                }
            });
        }
    });

    let tls_url = format!("https://{ip}:{}", addr.port());
    let env = setup_env(&tls_url, &tls_url).await;
    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    let (_, upload) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
    assert_eq!(upload["workers"][0]["plain_http"], false);

    // Succeeds over HTTPS WITHOUT allow_plain_http!
    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": upload["upload_id"],
            "worker_id": 1,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(resp["files"], 4);
    assert_eq!(calls.lock().unwrap().len(), 1);
    // Sweep hook runs cleanly too.
    (env.restore_sweep)();
}

#[tokio::test]
async fn dropped_worker_connection_keeps_pending_and_retry_on_same_box_settles_both() {
    // First worker accepts TCP and immediately closes without replying.
    let ip = local_private_ip();
    let drop_listener = TcpListener::bind((ip, 0)).await.unwrap();
    let drop_port = drop_listener.local_addr().unwrap().port();
    let drop_task = tokio::spawn(async move {
        if let Ok((stream, _)) = drop_listener.accept().await {
            drop(stream);
        }
    });
    let drop_url = format!("http://{ip}:{drop_port}");
    let (wb_url, _wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("vol-b".into()),
        files: 2,
        started: true,
    })
    .await;
    let env = setup_env(&drop_url, &wb_url).await;
    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    let digest = sha256_hex(&bundle);

    let (u1_st, u1) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
    assert_eq!(u1_st, StatusCode::OK, "{u1}");
    let (st1, resp1) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": u1["upload_id"],
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    drop_task.abort();
    assert_eq!(st1, StatusCode::GATEWAY_TIMEOUT, "{resp1}");
    let rows = backup_sources(&env.store, &digest);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, "pending");

    // Now replace worker 1's URL with a working fake worker and retry on box-a (worker 1).
    let (ok_url, _ok) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("vol-a-ok".into()),
        files: 2,
        started: true,
    })
    .await;
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET url = ?1 WHERE id = 1",
            rusqlite::params![ok_url],
        )
        .unwrap();
    });

    let (_, u2) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
    let (st2, resp2) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": u2["upload_id"],
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st2, StatusCode::OK, "{resp2}");
    let settled = backup_sources(&env.store, &digest);
    assert_eq!(
        settled.len(),
        1,
        "older pending row must be cleaned up: {settled:?}"
    );
    assert_eq!(settled[0].1, "restore");
    assert!(settled[0].2.contains("state:1:vol-a-ok"));
}

#[tokio::test]
async fn hanging_worker_times_out_as_outcome_unknown() {
    let ip = local_private_ip();
    let hang_listener = TcpListener::bind((ip, 0)).await.unwrap();
    let hang_port = hang_listener.local_addr().unwrap().port();
    let _hang_task = tokio::spawn(async move {
        if let Ok((_stream, _)) = hang_listener.accept().await {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .unwrap();
    let key_enc = store.fernet().encrypt_value(WORKER_KEY_A).unwrap();
    store.with_connection(|c| {
        c.execute(
            "INSERT INTO workers (id, client_id, name, url, status, api_key_enc, key_confirmed) \
             VALUES (1, 'c1', 'box-a', ?1, 'online', ?2, 1)",
            rusqlite::params![format!("http://{ip}:{hang_port}"), key_enc],
        )
        .unwrap();
    });
    let err = cashpilot_server::worker_proxy::proxy_to_worker_with_options(
        &store,
        None,
        1,
        reqwest::Method::POST,
        "/api/containers/mysterium/restore",
        None,
        Some(&json!({})),
        None,
        "en",
        Duration::from_millis(200),
        true,
        true,
    )
    .await
    .expect_err("hanging worker must time out");
    assert_eq!(err.status, StatusCode::GATEWAY_TIMEOUT);
    assert!(
        err.outcome_unknown,
        "timeout must mark outcome_unknown = true"
    );
}

#[tokio::test]
async fn lineage_across_two_exports_refuses_second_box() {
    let (wa_url, _wa) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("vol-sa".into()),
        files: 2,
        started: true,
    })
    .await;
    let (wb_url, wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("vol-sb".into()),
        files: 2,
        started: true,
    })
    .await;
    let env = setup_env(&wa_url, &wb_url).await;
    let f1 = make_bundle("mysterium", Some("box-b"), Some(PASSPHRASE));
    let f2 = make_bundle("mysterium", Some("box-b"), Some(PASSPHRASE));
    let sha1 = sha256_hex(&f1);
    let sha2 = sha256_hex(&f2);
    assert_ne!(sha1, sha2);

    // Record both exports from box-b sharing origin state:2:sid-1.
    let enc1 = env.store.fernet().encrypt_value(&sha1).unwrap();
    let enc2 = env.store.fernet().encrypt_value(&sha2).unwrap();
    env.store.with_connection(|c| {
        for enc in [&enc1, &enc2] {
            c.execute(
                "INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) \
                 VALUES('mysterium',2,'1','backup','state:2:sid-1 state:2:sid-1',?,'export')",
                rusqlite::params![enc],
            )
            .unwrap();
        }
    });

    // Restore f1 onto box-a (no confirm_name needed since known).
    let (st, u1) = post_upload(&env.app, &env.owner_cookie, f1, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(u1["known"], true);
    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": u1["upload_id"],
            "worker_id": 1,
            "allow_plain_http": true,
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{resp}");

    // Upload f2 (different hash, same lineage): box-a now holds the identity.
    let (st, u2) = post_upload(&env.app, &env.owner_cookie, f2, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(u2["known"], true);
    assert_eq!(u2["live_on"], json!(["box-a"]));

    // Restoring f2 onto box-b must be refused naming box-a.
    let (st, resp2) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": u2["upload_id"],
            "worker_id": 2,
            "allow_plain_http": true,
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp2}");
    assert!(resp2["detail"].as_str().unwrap().contains("box-a"));
    assert!(wb.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn expiry_timer_and_sweep_spare_inflight_restore() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let uploads = Arc::new(
        RestoreUploads::new(Some(data_dir.clone()), None).with_limits(
            // Long enough for a slow runner to take the hold below. Under one second the
            // sweep, which counts whole seconds, could also end it at once.
            Duration::from_secs(10),
            Duration::from_millis(50),
            65 * 1024 * 1024,
            Duration::from_secs(60),
        ),
    );
    let (store, _) = ServerStore::open(
        &data_dir,
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .unwrap();
    let store = Arc::new(store);
    let auth = Arc::new(
        AuthState::new(
            Arc::clone(&store),
            Secret::new("0123456789abcdef0123456789abcdef".to_owned()),
            BearerKeys::default(),
            0.0,
            SecureCookiePolicy::Never,
            false,
        )
        .unwrap(),
    );
    let app = identities_routes::routes_with_uploads(
        Arc::clone(&store),
        auth,
        None,
        Arc::clone(&uploads),
    );

    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/restore/upload")
                .body(Body::from(bundle))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 65536).await.unwrap()).unwrap();
    let uid = body["upload_id"].as_str().unwrap().to_owned();

    // Hold upload in flight before TTL fires.
    let (_entry, inflight_guard) = uploads.acquire_inflight(&uid, 0).unwrap();

    // Longer than the life for the timer, and a whole second more for the sweep.
    tokio::time::sleep(Duration::from_millis(11_200)).await;
    assert_eq!(
        uploads_on_disk(&data_dir).len(),
        1,
        "TTL timer must defer while restore is in flight"
    );

    // Explicit sweep while in flight must also spare the file.
    uploads.sweep();
    assert_eq!(
        uploads_on_disk(&data_dir).len(),
        1,
        "sweep must spare an expired upload while restore is in flight"
    );

    // Release in-flight guard; deferred expiry timer deletes the file.
    drop(inflight_guard);
    assert!(
        uploads_gone(&data_dir).await,
        "deferred timer must delete file after restore finishes"
    );
}

struct TestChannelBody {
    rx: tokio::sync::mpsc::Receiver<Result<hyper::body::Frame<Bytes>, axum::Error>>,
}

impl hyper::body::Body for TestChannelBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        self.rx.poll_recv(cx)
    }
}

#[tokio::test]
async fn sweep_spares_arriving_upload_and_arriving_counts_toward_limit_and_stream_cap() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let uploads = Arc::new(
        RestoreUploads::new(Some(data_dir.clone()), None).with_limits(
            Duration::from_secs(900),
            Duration::from_secs(1),
            1024, // 1 KiB stream cap for testing the streaming size limit
            Duration::from_secs(60),
        ),
    );
    let (store, _) = ServerStore::open(
        &data_dir,
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .unwrap();
    let store = Arc::new(store);
    let auth = Arc::new(
        AuthState::new(
            Arc::clone(&store),
            Secret::new("0123456789abcdef0123456789abcdef".to_owned()),
            BearerKeys::default(),
            0.0,
            SecureCookiePolicy::Never,
            false,
        )
        .unwrap(),
    );
    let app = identities_routes::routes_with_uploads(
        Arc::clone(&store),
        auth,
        None,
        Arc::clone(&uploads),
    );

    // Streaming body > max_bytes without Content-Length is refused with 413 and unlinked.
    let (tx_big, rx_big) = tokio::sync::mpsc::channel(4);
    let big_task = tokio::spawn({
        let app = app.clone();
        async move {
            app.oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/restore/upload")
                    .body(Body::new(TestChannelBody { rx: rx_big }))
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    });
    tx_big
        .send(Ok(hyper::body::Frame::data(Bytes::from(vec![b'A'; 600]))))
        .await
        .unwrap();
    tx_big
        .send(Ok(hyper::body::Frame::data(Bytes::from(vec![b'B'; 600]))))
        .await
        .unwrap();
    drop(tx_big);
    assert_eq!(
        big_task.await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert!(uploads_on_disk(&data_dir).is_empty());

    // 4 arriving uploads are spared by sweep and fill all 4 slots so a 5th gets 429.
    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    assert!(bundle.len() < 1024);
    let mut senders = Vec::new();
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tx.send(Ok(hyper::body::Frame::data(Bytes::copy_from_slice(
            &bundle[..4],
        ))))
        .await
        .unwrap();
        let app = app.clone();
        tasks.push(tokio::spawn(async move {
            app.oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/restore/upload")
                    .body(Body::new(TestChannelBody { rx }))
                    .unwrap(),
            )
            .await
            .unwrap()
        }));
        senders.push(tx);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while uploads_on_disk(&data_dir).len() < 4 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Sweep while all 4 are still arriving must spare all 4.
    uploads.sweep();
    assert_eq!(uploads_on_disk(&data_dir).len(), 4);

    // 5th upload while 4 are still arriving -> 429 Too Many Requests.
    let fifth = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/restore/upload")
                .body(Body::from(bundle.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fifth.status(), StatusCode::TOO_MANY_REQUESTS);

    // Finish all 4 arriving uploads -> all 4 succeed (200 OK).
    for tx in senders {
        tx.send(Ok(hyper::body::Frame::data(Bytes::copy_from_slice(
            &bundle[4..],
        ))))
        .await
        .unwrap();
        drop(tx);
    }
    for task in tasks {
        assert_eq!(task.await.unwrap().status(), StatusCode::OK);
    }
    assert_eq!(uploads_on_disk(&data_dir).len(), 4);
}

#[tokio::test]
async fn plain_http_checked_at_send_time_blocks_downgrade() {
    let (wa_url, wa) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: None,
        files: 1,
        started: true,
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(
        dir.path(),
        OpenOptions {
            allow_ephemeral_key: true,
            ..Default::default()
        },
    )
    .unwrap();
    let key_enc = store.fernet().encrypt_value(WORKER_KEY_A).unwrap();
    store.with_connection(|c| {
        c.execute(
            "INSERT INTO workers (id, client_id, name, url, status, api_key_enc, key_confirmed) \
             VALUES (1, 'c1', 'box-a', ?1, 'online', ?2, 1)",
            rusqlite::params![wa_url, key_enc],
        )
        .unwrap();
    });

    let err = cashpilot_server::worker_proxy::proxy_to_worker_with_options(
        &store,
        None,
        1,
        reqwest::Method::POST,
        "/api/containers/mysterium/restore",
        None,
        Some(&json!({"passphrase": PASSPHRASE})),
        None,
        "en",
        Duration::from_secs(5),
        true,
        false,
    )
    .await
    .expect_err("plain http without allow_plain_http must be refused at send time");
    assert_eq!(err.status, StatusCode::BAD_REQUEST);
    assert_eq!(err.detail["error"], "restore_plain_http");
    assert!(wa.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn passphrase_masked_in_plain_and_structured_worker_errors() {
    for body in [
        json!({"detail": format!("wrong passphrase: {PASSPHRASE}")}),
        json!({"detail": {"error": "step_up_rejected", "message": format!("rejected {PASSPHRASE}")}}),
    ] {
        let (wa_url, _wa) = start_fake_http_worker(FakeWorkerBehavior::Error {
            status: StatusCode::CONFLICT,
            body,
        })
        .await;
        let env = setup_env(&wa_url, &wa_url).await;
        let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
        let (_, upload) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
        let (st, resp) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": upload["upload_id"],
                "worker_id": 1,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{resp}");
        let resp_str = resp.to_string();
        assert!(
            !resp_str.contains(PASSPHRASE),
            "passphrase leaked in response: {resp_str}"
        );
        assert!(
            resp_str.contains("***"),
            "expected masked placeholder in {resp_str}"
        );
        for (_, _, detail) in audit_pairs(&env.store) {
            assert!(
                !detail.contains(PASSPHRASE),
                "passphrase leaked in audit detail: {detail}"
            );
        }
    }
}

#[tokio::test]
async fn post_answer_deploy_save_failure_still_settles_restore() {
    let (wa_url, wa) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: Some("vol-after-db-fail".into()),
        files: 2,
        started: true,
    })
    .await;
    let env = setup_env(&wa_url, &wa_url).await;
    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    let digest = sha256_hex(&bundle);

    // Force save_deployment_records to fail AFTER the worker has already answered 200 OK.
    env.store.with_connection(|c| {
        c.execute(
            "CREATE TRIGGER fail_deploy_insert BEFORE INSERT ON deployments \
             BEGIN SELECT RAISE(ABORT, 'simulated deploy save failure'); END;",
            [],
        )
        .unwrap();
    });

    let (_, upload) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
    let (st, _resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": upload["upload_id"],
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);

    // The ledger row MUST still be settled to 'restore' (NOT deleted as a refusal).
    let rows = backup_sources(&env.store, &digest);
    assert_eq!(rows.len(), 1, "expected settled restore row, got {rows:?}");
    assert_eq!(rows[0].1, "restore");
    assert!(rows[0].2.contains("state:1:vol-after-db-fail"));

    // No deployment is saved and no heartbeat has come since: the box still counts as
    // running this identity, so no other box may take it.
    let restore_on_b = async || {
        let bundle = bundle.clone();
        let (_, upload) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
        post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": upload["upload_id"],
                "worker_id": 2,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await
    };
    let calls = wa.calls.lock().unwrap().len();
    let (st, resp) = restore_on_b().await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert_eq!(wa.calls.lock().unwrap().len(), calls, "nothing was sent");

    env.store.with_connection(|c| {
        c.execute_batch("DROP TRIGGER fail_deploy_insert;").unwrap();
    });
    let heartbeat = |after: &str, listed: bool| {
        env.store.with_connection(|c| {
            c.execute(
                "UPDATE workers SET last_heartbeat = datetime('now', ?1), \
                 system_info = json_set(system_info, '$.containers_listed', json(?2)) WHERE id = 1",
                rusqlite::params![after, listed.to_string()],
            )
            .unwrap();
        });
    };
    // One that arrives just after the restore can hold a container list from before it, and
    // a partial one may have left the service out. Neither ends the protection.
    for (after, listed) in [("+30 seconds", true), ("+10 minutes", false)] {
        heartbeat(after, listed);
        let (st, resp) = restore_on_b().await;
        assert_eq!(st, StatusCode::CONFLICT, "{after} {listed}: {resp}");
    }

    // A full heartbeat well after the restore, without the service, does.
    heartbeat("+10 minutes", true);
    let (st, resp) = restore_on_b().await;
    assert_eq!(st, StatusCode::OK, "{resp}");
}

#[tokio::test]
async fn offline_old_or_running_worker_is_refused() {
    let (wa_url, wa) = start_fake_http_worker(FakeWorkerBehavior::Ok {
        state_id: None,
        files: 1,
        started: true,
    })
    .await;
    let env = setup_env(&wa_url, &wa_url).await;
    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    let (_, upload) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
    let uid = upload["upload_id"].as_str().unwrap().to_owned();

    // 1. Offline worker -> 409 naming offline.
    env.store.with_connection(|c| {
        c.execute("UPDATE workers SET status = 'offline' WHERE id = 1", [])
            .unwrap();
    });
    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": uid,
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(resp["detail"].as_str().unwrap().contains("offline"));

    // 2. Online worker without state_restore feature -> 409 naming update it.
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET status = 'online', system_info = ?1 WHERE id = 1",
            rusqlite::params![
                json!({"features": ["instances"], "containers_listed": true}).to_string()
            ],
        )
        .unwrap();
    });
    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": uid,
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(resp["detail"].as_str().unwrap().contains("update it"));

    // 3. Online worker with state_restore that already runs mysterium -> 409 naming already runs.
    env.store.with_connection(|c| {
        c.execute(
            "UPDATE workers SET system_info = ?1, containers = ?2 WHERE id = 1",
            rusqlite::params![
                json!({"features": ["instances", "state_backup", "state_restore", "isolation_default", "fence_gated"], "containers_listed": true}).to_string(),
                json!([{"slug": "mysterium", "status": "running"}]).to_string(),
            ],
        )
        .unwrap();
    });
    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": uid,
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": PASSPHRASE,
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(resp["detail"].as_str().unwrap().contains("already runs"));
    assert!(wa.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unmarked_5xx_and_numeric_left_keep_pending_while_restored_false_frees() {
    for (status, body, should_hold) in [
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"detail": "worker panicked"}),
            true,
        ),
        (
            StatusCode::NOT_IMPLEMENTED,
            json!({"detail": "not implemented"}),
            true,
        ),
        (
            StatusCode::INSUFFICIENT_STORAGE,
            json!({"detail": "no space left"}),
            true,
        ),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"detail": "cleaned up", "restored": false}),
            false,
        ),
        (
            StatusCode::CONFLICT,
            json!({"detail": "volume left behind", "left": 1}),
            true,
        ),
        (
            StatusCode::CONFLICT,
            json!({"detail": "nothing left", "left": 0}),
            false,
        ),
    ] {
        let (wa_url, wa) = start_fake_http_worker(FakeWorkerBehavior::Error { status, body }).await;
        let (wb_url, wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
            state_id: Some("state-box-b".to_owned()),
            files: 1,
            started: true,
        })
        .await;
        let env = setup_env(&wa_url, &wb_url).await;

        let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
        let digest = sha256_hex(&bundle);
        let (_, up1) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
        let (st1, resp1) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": up1["upload_id"],
                "worker_id": 1,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(st1, status, "{resp1}");
        assert_eq!(wa.calls.lock().unwrap().len(), 1);

        let sources: Vec<(i64, String)> = backup_sources(&env.store, &digest)
            .into_iter()
            .map(|(w, s, _)| (w, s))
            .collect();
        if should_hold {
            assert_eq!(
                sources,
                vec![(1, "pending".to_owned())],
                "status {status} must keep pending row"
            );
        } else {
            assert!(
                sources.is_empty(),
                "status {status} must free pending row, got {sources:?}"
            );
        }

        let (_, up2) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
        let (st2, resp2) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": up2["upload_id"],
                "worker_id": 2,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        if should_hold {
            assert_eq!(st2, StatusCode::CONFLICT, "status {status}: {resp2}");
            assert!(wb.calls.lock().unwrap().is_empty());
        } else {
            assert_eq!(st2, StatusCode::OK, "status {status}: {resp2}");
            assert_eq!(wb.calls.lock().unwrap().len(), 1);
        }
    }
}

#[tokio::test]
async fn unclear_restore_answers_keep_pending_and_audit_failed() {
    // A redirect never comes from the worker itself, so whatever its body says,
    // the worker behind it may have done the restore.
    for (answer, raw_body, expected) in [
        (200, "[]", 500),
        (200, "\"restored\"", 500),
        (200, "null", 500),
        (200, "5", 500),
        (302, "", 500),
        (302, "[]", 500),
        (302, "{}", 502),
        (307, "{\"detail\":\"moved\"}", 502),
        (302, "{\"left\":[\"v\"]}", 502),
    ] {
        let (wa_url, wa) = start_fake_http_worker(FakeWorkerBehavior::RawError {
            status: StatusCode::from_u16(answer).unwrap(),
            raw: raw_body.to_owned(),
        })
        .await;
        let (wb_url, wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
            state_id: Some("state-box-b".to_owned()),
            files: 1,
            started: true,
        })
        .await;
        let env = setup_env(&wa_url, &wb_url).await;

        let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
        let digest = sha256_hex(&bundle);
        let (_, up1) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
        let (st1, resp1) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": up1["upload_id"],
                "worker_id": 1,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(
            st1.as_u16(),
            expected,
            "answer {answer} {raw_body}: {resp1}"
        );
        assert_eq!(wa.calls.lock().unwrap().len(), 1);
        let sources: Vec<(i64, String)> = backup_sources(&env.store, &digest)
            .into_iter()
            .map(|(w, s, _)| (w, s))
            .collect();
        assert_eq!(
            sources,
            vec![(1, "pending".to_owned())],
            "answer {answer} {raw_body} must keep pending row"
        );
        let audits = audit_pairs(&env.store);
        assert!(
            audits
                .iter()
                .any(|(a, o, _)| a == "restore" && o == "failed"),
            "answer {answer} {raw_body} must audit failed, got {audits:?}"
        );
        assert!(
            !audits
                .iter()
                .any(|(a, o, _)| a == "restore" && o == "restored"),
            "answer {answer} {raw_body} must not audit restored, got {audits:?}"
        );

        let (_, up2) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
        let (st2, resp2) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": up2["upload_id"],
                "worker_id": 2,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(
            st2,
            StatusCode::CONFLICT,
            "answer {answer} {raw_body}: {resp2}"
        );
        assert!(wb.calls.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn passphrase_masking_leaves_fallback_and_error_key_and_masks_escaped() {
    // 1. Short passphrase matching letters in CashPilot's own fallback text must not mask fallback.
    let (wa_url, _) = start_fake_http_worker(FakeWorkerBehavior::Error {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        body: json!({"x": 1}),
    })
    .await;
    let env = setup_env(&wa_url, &wa_url).await;
    let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
    let (_, up) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": up["upload_id"],
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": "e",
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR, "{resp}");
    assert_eq!(
        resp["detail"],
        "Worker request failed (HTTP 500); the worker's log has the reason"
    );

    // 2. Structured error code in `error` key is never masked, while worker message is masked.
    let (wa_url, _) = start_fake_http_worker(FakeWorkerBehavior::Error {
        status: StatusCode::FORBIDDEN,
        body: json!({"detail": {"error": "step_up_rejected", "message": "Refused"}}),
    })
    .await;
    let env = setup_env(&wa_url, &wa_url).await;
    let (_, up) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
    let (st, resp) = post_restore(
        &env.app,
        &env.owner_cookie,
        json!({
            "upload_id": up["upload_id"],
            "worker_id": 1,
            "allow_plain_http": true,
            "confirm_name": "Mysterium",
            "passphrase": "e",
            "step_up_password": OWNER_PASSWORD,
        }),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{resp}");
    assert_eq!(resp["detail"]["error"], "step_up_rejected");
    assert_eq!(resp["detail"]["message"], "R***fus***d");

    // 3. Passphrase with quotes and backslash is masked in both raw and JSON-escaped form.
    let quoted_pass = "pa\"ss\\word-long";
    let escaped_quoted = serde_json::to_string(quoted_pass).unwrap();
    let escaped_inner = &escaped_quoted[1..escaped_quoted.len() - 1];
    for body in [
        json!({"detail": format!("bad {escaped_quoted} end")}),
        json!({"detail": {"error": "step_up_rejected", "message": format!("bad {escaped_quoted} end")}}),
    ] {
        let (wa_url, _) = start_fake_http_worker(FakeWorkerBehavior::Error {
            status: StatusCode::CONFLICT,
            body,
        })
        .await;
        let env = setup_env(&wa_url, &wa_url).await;
        let (_, up) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
        let (st, resp) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": up["upload_id"],
                "worker_id": 1,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": quoted_pass,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{resp}");
        let resp_str = resp.to_string();
        assert!(
            !resp_str.contains(quoted_pass) && !resp_str.contains(escaped_inner),
            "escaped passphrase leaked in response: {resp_str}"
        );
        assert!(resp_str.contains("***"), "expected *** in {resp_str}");
        for (_, _, detail) in audit_pairs(&env.store) {
            assert!(
                !detail.contains(quoted_pass) && !detail.contains(escaped_inner),
                "escaped passphrase leaked in audit detail: {detail}"
            );
        }
    }
}

#[tokio::test]
async fn ledger_update_failure_after_good_restore_keeps_pending_and_blocks_other_box() {
    for (label, sql) in [
        (
            "settle update",
            "CREATE TRIGGER fail_settle BEFORE UPDATE ON device_identities WHEN OLD.source='pending' BEGIN SELECT RAISE(ABORT,'x'); END;",
        ),
        (
            "old row delete",
            "CREATE TRIGGER fail_old_delete BEFORE DELETE ON device_identities BEGIN SELECT RAISE(ABORT,'x'); END;",
        ),
    ] {
        let (wa_url, _) = start_fake_http_worker(FakeWorkerBehavior::Ok {
            state_id: Some("state-box-a".to_owned()),
            files: 1,
            started: true,
        })
        .await;
        let (wb_url, wb) = start_fake_http_worker(FakeWorkerBehavior::Ok {
            state_id: Some("state-box-b".to_owned()),
            files: 1,
            started: true,
        })
        .await;
        let env = setup_env(&wa_url, &wb_url).await;

        let bundle = make_bundle("mysterium", None, Some(PASSPHRASE));
        let digest = sha256_hex(&bundle);
        let enc = env.store.fernet().encrypt_value(&digest).unwrap();
        env.store.with_connection(|c| {
            c.execute(
                "INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source) VALUES('mysterium',1,'1','backup','state:1:file:aa',?1,'pending')",
                [enc],
            )
            .unwrap();
            c.execute_batch(sql).unwrap();
        });

        let (_, up1) = post_upload(&env.app, &env.owner_cookie, bundle.clone(), None).await;
        let (st1, resp1) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": up1["upload_id"],
                "worker_id": 1,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(st1, StatusCode::OK, "{label}: {resp1}");
        let rows = backup_sources(&env.store, &digest);
        assert!(
            rows.iter().any(|(w, s, _)| *w == 1 && s == "pending"),
            "{label}: expected pending row to stay, got {rows:?}"
        );

        // Remove deployment records so only the ledger can block box-b.
        env.store.with_connection(|c| {
            for table in ["deployments", "worker_deployments", "deployment_specs"] {
                let _ = c.execute(&format!("DELETE FROM {table}"), []);
            }
        });

        let (_, up2) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
        let (st2, resp2) = post_restore(
            &env.app,
            &env.owner_cookie,
            json!({
                "upload_id": up2["upload_id"],
                "worker_id": 2,
                "allow_plain_http": true,
                "confirm_name": "Mysterium",
                "passphrase": PASSPHRASE,
                "step_up_password": OWNER_PASSWORD,
            }),
            None,
        )
        .await;
        assert_eq!(st2, StatusCode::CONFLICT, "{label}: {resp2}");
        assert!(wb.calls.lock().unwrap().is_empty());
    }
}

/// Which boxes the dashboard says run the node of a backup file, when box-a is the one the file
/// was last seen on, ten minutes ago, on volume vol-a.
async fn live_on(source: &str, containers: Value, listed: bool, heartbeat: &str) -> Value {
    let env = setup_env("http://192.0.2.1:8081", "http://192.0.2.2:8081").await;
    let bundle = make_bundle("mysterium", Some("box-b"), Some(PASSPHRASE));
    let sha = env
        .store
        .fernet()
        .encrypt_value(&sha256_hex(&bundle))
        .unwrap();
    env.store.with_connection(|c| {
        c.execute(
            "INSERT INTO device_identities(slug,worker_id,instance,kind,name,value_encrypted,source,last_seen) \
             VALUES('mysterium',1,'1','backup','state:2:sid-1 state:1:vol-a',?1,?2,datetime('now','-10 minutes'))",
            rusqlite::params![sha, source],
        )
        .unwrap();
        c.execute(
            "UPDATE workers SET containers=?1, last_heartbeat=datetime('now',?2), \
             system_info=json_set(system_info,'$.containers_listed',json(?3)) WHERE id=1",
            rusqlite::params![containers.to_string(), heartbeat, listed.to_string()],
        )
        .unwrap();
    });
    let (status, preview) = post_upload(&env.app, &env.owner_cookie, bundle, None).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["known"], true, "{preview}");
    preview["live_on"].clone()
}

fn node_on(volume: Option<&str>) -> Value {
    let mut container = json!({"slug": "mysterium", "status": "running"});
    if let Some(volume) = volume {
        container["state_id"] = json!(volume);
    }
    container
}

/// A backup goes back to one box only: the one that had it must be known to have let it go.
#[tokio::test]
async fn a_box_lets_go_of_a_node_only_when_a_later_full_heartbeat_shows_it() {
    const AFTER: &str = "-1 minutes";
    const BEFORE: &str = "-20 minutes";
    let (free, held) = (json!([]), json!(["box-a"]));
    let (same, other) = (node_on(Some("vol-a")), node_on(Some("vol-z")));
    for source in ["restore", "export"] {
        for (case, containers, listed, heartbeat, expected) in [
            ("same volume", json!([same]), true, AFTER, &held),
            ("another volume", json!([other]), true, AFTER, &free),
            ("seen before it", json!([other]), true, BEFORE, &held),
            ("one of two", json!([other, same]), true, AFTER, &held),
            (
                "volume not named",
                json!([node_on(None)]),
                true,
                AFTER,
                &held,
            ),
            (
                "one of two not named",
                json!([other, node_on(None)]),
                true,
                AFTER,
                &held,
            ),
            ("part of the list", json!([other]), false, AFTER, &held),
            ("no list", json!([]), false, AFTER, &held),
            ("gone", json!([]), true, AFTER, &free),
        ] {
            let live = live_on(source, containers, listed, heartbeat).await;
            assert_eq!(&live, expected, "{source}: {case}");
        }
    }
    // A restore that no heartbeat could report yet still counts.
    assert_eq!(live_on("restore", json!([]), true, BEFORE).await, held);
}
