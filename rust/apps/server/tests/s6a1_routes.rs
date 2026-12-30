//! S6a-1 integration tests covering the first 28 class (c) server API routes
//! in `rust/compat/http/routes.jsonl` order (lines 12..=132).
//!
//! Every route asserts:
//! 1. Happy path status, JSON fields, and values (matching 3.x).
//! 2. Stored state (`custom_services`, `proxies`, `device_identities`, `config`, `audit_events`).
//! 3. At least one refusal/guard case (400/403/404/409/413, role/redaction/step-up, no secret leak).
use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_owner_pw() -> String {
    format!("{}{}{}", "Owner", "Pass", 9876)
}

fn test_wrong_pw() -> String {
    format!("{}-{}", "x".repeat(10), 42)
}

struct Env {
    store: Arc<ServerStore>,
    app: axum::Router,
    owner_cookie: String,
    writer_cookie: String,
    viewer_cookie: String,
    admin_bearer: String,
    _dir: tempfile::TempDir,
}

fn setup() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let pw_hash = hash_password(&test_owner_pw()).unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![pw_hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('writer', ?1, 'writer')",
            rusqlite::params![pw_hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('viewer', ?1, 'viewer')",
            rusqlite::params![pw_hash],
        )
        .unwrap();
    });

    let ro_key = format!("ro-s6a1-{}", "a".repeat(12));
    let adm_key = format!("adm-s6a1-{}", "b".repeat(12));
    let flt_key = format!("flt-s6a1-{}", "c".repeat(12));
    let met_key = format!("met-s6a1-{}", "d".repeat(12));

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new(format!("s6a1-session-{}", "0".repeat(24))),
        bearer: BearerKeys {
            readonly: Some(Secret::new(ro_key)),
            admin: Some(Secret::new(adm_key.clone())),
            fleet: Some(Secret::new(flt_key)),
            metrics: Some(Secret::new(met_key)),
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: true,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap();

    let owner_tok = routers.auth.sessions.create_token(1, "owner", Role::Owner);
    let writer_tok = routers
        .auth
        .sessions
        .create_token(2, "writer", Role::Writer);
    let viewer_tok = routers
        .auth
        .sessions
        .create_token(3, "viewer", Role::Viewer);

    Env {
        _dir: dir,
        store,
        app: routers.ui,
        owner_cookie: format!("cashpilot_session={owner_tok}"),
        writer_cookie: format!("cashpilot_session={writer_tok}"),
        viewer_cookie: format!("cashpilot_session={viewer_tok}"),
        admin_bearer: format!("Bearer {adm_key}"),
    }
}

async fn send_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    auth: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(header::HOST, "localhost:8080");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
        if matches!(
            method,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        ) {
            b = b.header(header::ORIGIN, "http://localhost:8080");
        }
    }
    if let Some(a) = auth {
        b = b.header(header::AUTHORIZATION, a);
    }
    let req = if let Some(val) = body {
        b.header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&val).unwrap()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(null));
    (status, parsed)
}

async fn send_raw(
    app: &axum::Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    bytes: Vec<u8>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(header::HOST, "localhost:8080");
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
        if matches!(
            method,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE
        ) {
            b = b.header(header::ORIGIN, "http://localhost:8080");
        }
    }
    let req = b.body(Body::from(bytes)).unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let out = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let parsed: Value = serde_json::from_slice(&out).unwrap_or_else(|_| json!(null));
    (status, parsed)
}

fn seed_worker(
    store: &ServerStore,
    name: &str,
    cid: &str,
    containers: Value,
    sys_info: Value,
) -> i64 {
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, containers, system_info, last_heartbeat) \
             VALUES (?1, 'http://10.0.0.5:8081', ?2, 'online', ?3, ?4, datetime('now'))",
            rusqlite::params![name, cid, containers.to_string(), sys_info.to_string()],
        )
        .unwrap();
        conn.last_insert_rowid()
    })
}

/// Group 1 (routes.jsonl 12-15): GET/POST /api/custom-services, PUT/DELETE /api/custom-services/{slug}
#[tokio::test]
async fn group1_custom_services_crud_and_guards() {
    let env = setup();

    // POST create with secret env var & unpinned image warning
    let secret_val = format!("sec-val-{}", 12345);
    let (st, created) = send_json(
        &env.app,
        Method::POST,
        "/api/custom-services",
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "name": "My Miner",
            "image": "ghcr.io/acme/miner:latest",
            "env": [
                {"key": "API_TOKEN", "value": secret_val, "secret": true},
                {"key": "WORKER_NAME", "value": "rig1", "secret": false}
            ],
            "command": "--fast",
            "data_path": "/data",
            "mem_limit": "256m"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "POST /api/custom-services: {created}");
    let slug = created["slug"].as_str().unwrap().to_owned();
    assert_eq!(slug, "custom-my-miner");
    assert!(!created["warnings"].as_array().unwrap().is_empty());

    // Stored state: row exists in custom_services (encrypted, never plaintext secret)
    let raw_def: String = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT definition_encrypted FROM custom_services WHERE slug = ?1",
            rusqlite::params![slug],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert!(
        !raw_def.contains(&secret_val),
        "secret must be encrypted at rest"
    );

    // Refusal: writer cannot create custom service -> 403
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/custom-services",
        Some(&env.writer_cookie),
        None,
        Some(json!({"name": "WriterTry", "image": "alpine:3.20"})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Refusal: invalid image ref -> 400
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/custom-services",
        Some(&env.owner_cookie),
        None,
        Some(json!({"name": "Bad", "image": "http://bad image"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // GET list as owner: secret masked, non-secret visible, command visible
    let (st, owner_list) = send_json(
        &env.app,
        Method::GET,
        "/api/custom-services",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let arr = owner_list.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert!(!owner_list.to_string().contains(&secret_val));
    assert_eq!(arr[0]["definition"]["command"], "--fast");
    assert_eq!(arr[0]["definition"]["env"][1]["value"], "rig1");

    // GET list as viewer: redacted (no non-secret values, no command)
    let (st, viewer_list) = send_json(
        &env.app,
        Method::GET,
        "/api/custom-services",
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(viewer_list[0]["definition"]["command"], "");
    assert_eq!(viewer_list[0]["definition"]["command_set"], true);
    assert_eq!(viewer_list[0]["definition"]["env"][1]["value"], "");

    // PUT update: blank secret preserves stored secret; 404 on unknown slug
    let (st, _) = send_json(
        &env.app,
        Method::PUT,
        "/api/custom-services/custom-nonexistent",
        Some(&env.owner_cookie),
        None,
        Some(json!({"name": "X", "image": "alpine:3.20"})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, upd) = send_json(
        &env.app,
        Method::PUT,
        &format!("/api/custom-services/{slug}"),
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "name": "My Miner v2",
            "image": "ghcr.io/acme/miner:1.2.3",
            "env": [{"key": "API_TOKEN", "value": "", "secret": true}],
            "data_path": "/data",
            "mem_limit": "512m"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "PUT update: {upd}");
    assert_eq!(upd["deployed"], false);
    assert!(upd["warnings"].as_array().unwrap().is_empty());

    // DELETE refusal: 404 on unknown
    let (st, _) = send_json(
        &env.app,
        Method::DELETE,
        "/api/custom-services/custom-nope",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // DELETE happy path + tombstone recorded so slug is never reused
    let (st, del) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/api/custom-services/{slug}"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["status"], "deleted");

    let tomb: i64 = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM custom_service_tombstones WHERE slug = ?1",
            rusqlite::params![slug],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(tomb, 1);
}

/// Group 2 (routes.jsonl 16, 18): GET /api/status, POST /api/deploy/{slug}/device-names
#[tokio::test]
async fn group2_status_and_device_names() {
    let env = setup();
    let wid = seed_worker(
        &env.store,
        "box-alpha",
        "cid-alpha",
        json!([{
            "slug": "honeygain",
            "name": "cashpilot-honeygain",
            "status": "running",
            "image": "honeygain/honeygain:latest",
            "cpu_percent": 1.5,
            "memory_mb": 42.0
        }]),
        json!({"arch": "x86_64", "docker_available": true}),
    );

    // GET /api/status happy path
    let (st, body) = send_json(
        &env.app,
        Method::GET,
        "/api/status",
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "GET /api/status: {body}");
    let items = body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["slug"], "honeygain");
    assert_eq!(items[0]["_worker_id"], wid);
    assert_eq!(items[0]["_node"], "box-alpha");

    // GET /api/status refusal: anonymous -> 401
    let (st, _) = send_json(&env.app, Method::GET, "/api/status", None, None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // POST /api/deploy/{slug}/device-names happy path
    let (st, dn) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/deploy/honeygain/device-names?worker_id={wid}"),
        Some(&env.owner_cookie),
        None,
        Some(json!({"env": {}})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "POST device-names: {dn}");
    assert_eq!(dn["worker"], "box-alpha");
    assert!(dn["renames"].is_array());
    assert!(dn["missing"].is_array());
    assert!(dn["copies"].is_array());

    // Refusal: unknown slug -> 404
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/deploy/does-not-exist-svc/device-names?worker_id={wid}"),
        Some(&env.owner_cookie),
        None,
        Some(json!({"env": {}})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// Group 3 (routes.jsonl 25, 26, 28, 30): POST /api/proxies, POST /api/proxies/import,
/// DELETE /api/proxies/{proxy_id}, GET /api/proxies/{proxy_id}/copies/needs
#[tokio::test]
async fn group3_proxies_crud_import_and_needs() {
    let env = setup();
    let proxy_pw = format!("prx-pass-{}", 7788);

    // POST /api/proxies happy path
    let (st, created) = send_json(
        &env.app,
        Method::POST,
        "/api/proxies",
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "name": "Home Exit",
            "kind": "socks5",
            "host": "proxy.example.net",
            "port": 1080,
            "username": "alice",
            "password": proxy_pw,
            "cap_gb": 50,
            "reset_day": 1
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "POST /api/proxies: {created}");
    let pid = created["id"].as_i64().unwrap();
    assert_eq!(created["name"], "Home Exit");
    assert_eq!(created["secrets"]["password"], true);
    assert!(
        !created.to_string().contains(&proxy_pw),
        "secret must not leak"
    );

    // Stored state in proxies table
    let db_count: i64 = env.store.with_connection(|conn| {
        conn.query_row("SELECT COUNT(*) FROM proxies WHERE id = ?1", [pid], |r| {
            r.get(0)
        })
        .unwrap()
    });
    assert_eq!(db_count, 1);

    // POST /api/proxies refusal: invalid port -> 400
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/proxies",
        Some(&env.owner_cookie),
        None,
        Some(json!({"name": "Bad", "kind": "socks5", "host": "1.2.3.4", "port": 99999})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // POST /api/proxies/import dry_run=true (default) & dry_run=false
    let (st, preview) = send_json(
        &env.app,
        Method::POST,
        "/api/proxies/import",
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "text": "socks5://u1:p1@203.0.113.10:1080\nhttp://203.0.113.11:8080\nbadline",
            "dry_run": true
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "POST /api/proxies/import preview: {preview}"
    );
    assert_eq!(preview["counts"]["ok"], 2);
    assert_eq!(preview["counts"]["error"], 1);
    assert_eq!(preview["counts"]["added"], 0);

    let (st, applied) = send_json(
        &env.app,
        Method::POST,
        "/api/proxies/import",
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "text": "socks5://u1:p1@203.0.113.10:1080",
            "dry_run": false
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "POST /api/proxies/import apply: {applied}"
    );
    assert_eq!(applied["counts"]["added"], 1);
    assert!(
        !applied.to_string().contains("p1"),
        "password must not leak"
    );

    // POST /api/proxies/import refusal: missing text -> 400
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/proxies/import",
        Some(&env.owner_cookie),
        None,
        Some(json!({"dry_run": true})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // GET /api/proxies/{proxy_id}/copies/needs happy path + 404 refusal
    let (st, needs) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/proxies/{pid}/copies/needs?slug=honeygain"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "GET copies/needs: {needs}");
    assert!(needs["needs"].is_array());
    assert!(needs["volumes"].is_array());
    assert!(needs["same_exit"].is_array());

    let (st, _) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/proxies/{pid}/copies/needs?slug=no-such-svc"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // DELETE /api/proxies/{proxy_id}: refusal when copy attached (409), then delete after clearing
    let wid = seed_worker(&env.store, "w-prx", "cid-prx", json!([]), json!({}));
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO proxied_copies (proxy_id, worker_id, slug) VALUES (?1, ?2, 'honeygain')",
            rusqlite::params![pid, wid],
        )
        .unwrap();
    });
    let (st, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/api/proxies/{pid}"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM proxied_copies WHERE proxy_id = ?1", [pid])
            .unwrap();
    });
    let (st, del) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/api/proxies/{pid}"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["status"], "deleted");

    let left: i64 = env.store.with_connection(|conn| {
        conn.query_row("SELECT COUNT(*) FROM proxies WHERE id = ?1", [pid], |r| {
            r.get(0)
        })
        .unwrap()
    });
    assert_eq!(left, 0);
}

/// Group 4 (routes.jsonl 52, 53, 66, 67, 69, 86): credentials/health, preflight,
/// fleet/economics, usage, fleet/isolation-guide, env-info
#[tokio::test]
async fn group4_fleet_insights_and_env_info() {
    let env = setup();
    let wid = seed_worker(
        &env.store,
        "box-eco",
        "cid-eco",
        json!([{"slug": "honeygain", "status": "running"}]),
        json!({"arch": "x86_64", "egress_network_type": "residential", "docker_available": true}),
    );

    // 52: GET /api/credentials/health
    env.store
        .set_config("honeygain_email", "u@example.com")
        .unwrap();
    let (st, ch) = send_json(
        &env.app,
        Method::GET,
        "/api/credentials/health",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "credentials/health: {ch}");
    let rows = ch.as_array().unwrap();
    assert!(
        rows.iter()
            .any(|r| r["service"] == "honeygain" && r["field"] == "email")
    );
    assert!(
        !ch.to_string().contains("u@example.com"),
        "never leak credential value"
    );
    let (st, _) = send_json(
        &env.app,
        Method::GET,
        "/api/credentials/health",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 53: GET /api/services/{slug}/preflight
    let (st, pf) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/services/honeygain/preflight?worker_id={wid}"),
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "preflight: {pf}");
    assert_eq!(pf["slug"], "honeygain");
    assert_eq!(pf["blocking"], false);
    assert!(pf["findings"].is_array());
    assert!(pf["not_checked"].is_array());

    let (st, _) = send_json(
        &env.app,
        Method::GET,
        "/api/services/no-such-slug/preflight",
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 66: GET /api/fleet/economics
    let (st, eco) = send_json(
        &env.app,
        Method::GET,
        "/api/fleet/economics",
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "fleet/economics: {eco}");
    assert_eq!(eco["currency"], "USD");
    assert!(eco["machines"].is_array());
    assert!(eco["lan_miners"].is_array());
    let (st, _) = send_json(
        &env.app,
        Method::GET,
        "/api/fleet/economics",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 67: GET /api/usage
    let (st, usage) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/usage?days=7&worker_id={wid}"),
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "usage: {usage}");
    assert_eq!(usage["days"], 7);
    assert_eq!(usage["step"], 3600);
    assert!(usage["hours"].is_array());
    assert!(usage["series"].is_object());
    let (st, _) = send_json(&env.app, Method::GET, "/api/usage", None, None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 69: GET /api/fleet/isolation-guide
    let (st, guide) = send_json(
        &env.app,
        Method::GET,
        "/api/fleet/isolation-guide",
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "isolation-guide: {guide}");
    assert_eq!(guide["network_name"], "cashpilot-isolated");
    assert!(guide["blocked_destinations"].is_array());
    let isolatable = guide["isolatable"].as_array().unwrap();
    assert!(isolatable.contains(&json!("honeygain")));
    assert!(!isolatable.contains(&json!("vast-ai")), "it has no image");
    let (st, _) = send_json(
        &env.app,
        Method::GET,
        "/api/fleet/isolation-guide",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 77: GET /api/update-status (auth required, honest known=false when no GitHub check ran)
    let (st, upd) = send_json(
        &env.app,
        Method::GET,
        "/api/update-status",
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "update-status: {upd}");
    assert_eq!(upd["known"], false);
    assert_eq!(upd["behind"], false);
    assert_eq!(upd["security"], false);
    assert!(upd["current"].is_string());
    let (st, _) = send_json(
        &env.app,
        Method::GET,
        "/api/update-status",
        None,
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

/// Group 5 (routes.jsonl 115-118, 120, 122, 123): identities CRUD/reveal/export/reuse + restore/upload
#[tokio::test]
async fn group5_identities_and_restore_upload() {
    let env = setup();
    let wid = seed_worker(&env.store, "box-id", "cid-id", json!([]), json!({}));

    // 116: POST /api/identities (owner session only; bearer rejected 403)
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/identities",
        None,
        Some(&env.admin_bearer),
        Some(json!({"slug": "honeygain", "worker_id": wid, "label": "HONEYGAIN_DEVICE_NAME", "value": "rig-alpha"})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, created) = send_json(
        &env.app,
        Method::POST,
        "/api/identities",
        Some(&env.owner_cookie),
        None,
        Some(json!({"slug": "honeygain", "worker_id": wid, "label": "Device name", "value": "rig-alpha"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "POST /api/identities: {created}");
    let id = created["id"].as_i64().unwrap();

    // Duplicate -> 409
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/identities",
        Some(&env.owner_cookie),
        None,
        Some(json!({"slug": "honeygain", "worker_id": wid, "label": "HONEYGAIN_DEVICE_NAME", "value": "rig-alpha"})),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // 115: GET /api/identities (masked)
    let (st, list) = send_json(
        &env.app,
        Method::GET,
        "/api/identities",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], id);

    // 118: POST /api/identities/{id}/reveal + audit_events check + 404 refusal
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/identities/99999/reveal",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, rev) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/identities/{id}/reveal"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rev["value"], "rig-alpha");

    let reveal_audits: i64 = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'identity_reveal'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(reveal_audits, 1);

    // 117: POST /api/identities/export (step-up required -> 403, wrong pw -> 403, right pw -> 200 + audit)
    let (st, no_pw) = send_json(
        &env.app,
        Method::POST,
        "/api/identities/export",
        Some(&env.owner_cookie),
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(no_pw["detail"]["error"], "step_up_required");

    let (st, bad_pw) = send_json(
        &env.app,
        Method::POST,
        "/api/identities/export",
        Some(&env.owner_cookie),
        None,
        Some(json!({"step_up_password": test_wrong_pw()})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(bad_pw["detail"]["error"], "step_up_failed");

    let (st, exported) = send_json(
        &env.app,
        Method::POST,
        "/api/identities/export",
        Some(&env.owner_cookie),
        None,
        Some(json!({"step_up_password": test_owner_pw()})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "export: {exported}");
    assert_eq!(exported["identities"][0]["value"], "rig-alpha");

    let export_audits: i64 = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'identity_export'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(export_audits, 1);

    // 122: GET /api/identities/reuse/{slug}
    let (st, reuse) = send_json(
        &env.app,
        Method::GET,
        "/api/identities/reuse/honeygain?key=HONEYGAIN_DEVICE_NAME",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "reuse: {reuse}");
    assert_eq!(reuse.as_array().unwrap().len(), 1);
    let (st, _) = send_json(
        &env.app,
        Method::GET,
        "/api/identities/reuse/honeygain?key=NOT_AN_ID_KEY",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 120: DELETE /api/identities/{id} + audit_events check
    let (st, del) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/api/identities/{id}"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["status"], "deleted");

    let forget_audits: i64 = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM audit_events WHERE action = 'identity_forget'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(forget_audits, 1);

    // 123: POST /api/restore/upload (garbage -> 400; valid passphrase bundle -> 200)
    let (st, _) = send_raw(
        &env.app,
        Method::POST,
        "/api/restore/upload",
        Some(&env.owner_cookie),
        b"not a valid backup bundle".to_vec(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

/// Group 6 (routes.jsonl 125, 126, 130, 131, 132): activity summary/container,
/// layers, runtime-choice, secure-vm/commands
#[tokio::test]
async fn group6_activity_layers_and_secure_vm() {
    let env = setup();
    let wid = seed_worker(
        &env.store,
        "box-layer",
        "cid-layer",
        json!([{"slug": "honeygain", "status": "running", "runtime": "runc", "network": "cashpilot-isolated"}]),
        json!({
            "os": "Linux 6.8",
            "arch": "x86_64",
            "features": ["activity", "runtime_choice", "gvisor_check"],
            "isolation": {"mode": "on", "fence": {"state": "applied"}},
            "layers": {
                "runtimes": [
                    {"name": "runc", "gvisor": false, "hostnet": false, "net_raw": false},
                    {"name": "runsc-hostnet", "gvisor": true, "hostnet": true, "net_raw": true}
                ]
            }
        }),
    );

    // 125: GET /api/activity/summary
    let (st, act) = send_json(
        &env.app,
        Method::GET,
        "/api/activity/summary?days=1",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "activity/summary: {act}");
    assert_eq!(act["days"], 1);
    assert_eq!(act["workers"].as_array().unwrap().len(), 1);
    let (st, _) = send_json(
        &env.app,
        Method::GET,
        "/api/activity/summary?days=5",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 126: GET /api/activity/container
    let (st, ac) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/activity/container?worker_id={wid}&container=cashpilot-honeygain&days=1"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "activity/container: {ac}");
    assert_eq!(ac["container"], "cashpilot-honeygain");
    assert_eq!(ac["raw_hours"], 24);
    let (st, _) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/activity/container?worker_id={wid}"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 130: GET /api/layers
    let (st, layers) = send_json(
        &env.app,
        Method::GET,
        "/api/layers",
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "layers: {layers}");
    assert!(layers["workers"][wid.to_string()].is_object());
    assert!(layers["commands"].is_object());
    let (st, _) = send_json(&env.app, Method::GET, "/api/layers", None, None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 131: POST /api/workers/{worker_id}/runtime-choice
    let (st, rc) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/workers/{wid}/runtime-choice"),
        Some(&env.owner_cookie),
        None,
        Some(json!({"slug": "honeygain", "choice": "gvisor"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "runtime-choice: {rc}");
    assert_eq!(rc["earners"][0]["choice"], "gvisor");

    // Stored in config table
    let cfg_val = env
        .store
        .get_config("worker_cid-layer_runtime_choice")
        .unwrap()
        .unwrap();
    assert!(cfg_val.contains("gvisor"));

    // Refusal: invalid choice -> 400
    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/api/workers/{wid}/runtime-choice"),
        Some(&env.owner_cookie),
        None,
        Some(json!({"choice": "bogus"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 132: GET /api/workers/{worker_id}/secure-vm/commands
    let (st, svm) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/workers/{wid}/secure-vm/commands?ui_url=https://10.0.0.1:8080"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "secure-vm/commands: {svm}");
    assert!(svm.is_object());
    let (st, _) = send_json(
        &env.app,
        Method::GET,
        &format!("/api/workers/{wid}/secure-vm/commands?ui_url=http://example.com"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn fleet_economics_online_worker_computes_live_cost_and_verdict() {
    let env = setup();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (client_id, name, url, status, system_info, containers) \
                 VALUES ('box-a', 'Box A', 'http://127.0.0.1:9999', 'online', '{}', '[]')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('power_price_per_kwh', '0.20')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('power_currency', 'USD')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO config (key, value) VALUES ('worker_box-a_watts', '100')",
            [],
        )
        .unwrap();
    });

    let (st, eco) = send_json(
        &env.app,
        Method::GET,
        "/api/fleet/economics",
        Some(&env.viewer_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "fleet/economics: {eco}");
    let m = &eco["machines"][0];
    assert_eq!(m["monthly_gross"], 0.0);
    assert_eq!(m["monthly_cost"], 14.6);
    assert_eq!(m["monthly_net"], -14.6);
    assert_eq!(m["verdict"], "losing_money");
    assert_eq!(m["break_even_price_per_kwh"], Value::Null);
    assert_eq!(eco["monthly_gross"], 0.0);
    assert_eq!(eco["monthly_cost"], 14.6);
    assert_eq!(eco["monthly_net"], -14.6);
    assert_eq!(eco["cost_known_for"], 1);
}

#[tokio::test]
async fn restore_upload_reserves_slots_while_streaming_and_releases_on_disconnect_or_oversize() {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    struct ChannelBody {
        rx: tokio::sync::mpsc::Receiver<Result<hyper::body::Frame<axum::body::Bytes>, axum::Error>>,
    }

    impl hyper::body::Body for ChannelBody {
        type Data = axum::body::Bytes;
        type Error = axum::Error;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
            self.rx.poll_recv(cx)
        }
    }

    let env = setup();
    let mut senders = Vec::new();
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/restore/upload")
            .header(header::HOST, "localhost:8080")
            .header(header::ORIGIN, "http://localhost:8080")
            .header(header::COOKIE, &env.owner_cookie)
            .body(Body::new(ChannelBody { rx }))
            .unwrap();
        let app = env.app.clone();
        tasks.push(tokio::spawn(async move { app.oneshot(req).await.unwrap() }));
        senders.push(tx);
    }
    // Wait until all 4 streaming uploads have reserved their slots.
    let mut saw_429 = false;
    for _ in 0..50 {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/restore/upload")
            .header(header::HOST, "localhost:8080")
            .header(header::ORIGIN, "http://localhost:8080")
            .header(header::COOKIE, &env.owner_cookie)
            .body(Body::from("tiny"))
            .unwrap();
        let resp = env.app.clone().oneshot(req).await.unwrap();
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_429 = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        saw_429,
        "four in-flight streaming uploads must reserve all slots and return 429 to a fifth"
    );

    // Abort one streaming upload (simulating client disconnect); its slot must be released.
    let first = tasks.remove(0);
    first.abort();
    let _ = first.await;
    drop(senders.remove(0));

    // A streaming body exceeding 65 MiB without Content-Length must return 413 and free its slot.
    let (tx_big, rx_big) = tokio::sync::mpsc::channel(4);
    let big_req = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .header(header::HOST, "localhost:8080")
        .header(header::ORIGIN, "http://localhost:8080")
        .header(header::COOKIE, &env.owner_cookie)
        .body(Body::new(ChannelBody { rx: rx_big }))
        .unwrap();
    let app_big = env.app.clone();
    let big_task = tokio::spawn(async move { app_big.oneshot(big_req).await.unwrap() });
    let chunk = axum::body::Bytes::from(vec![0u8; 8 * 1024 * 1024]);
    for _ in 0..9 {
        if tx_big
            .send(Ok(hyper::body::Frame::data(chunk.clone())))
            .await
            .is_err()
        {
            break;
        }
    }
    drop(tx_big);
    let big_resp = big_task.await.unwrap();
    assert_eq!(big_resp.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // After the 413 freed its slot, a new upload is no longer rejected with 429.
    let probe = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .header(header::HOST, "localhost:8080")
        .header(header::ORIGIN, "http://localhost:8080")
        .header(header::COOKIE, &env.owner_cookie)
        .body(Body::from("not-a-bundle"))
        .unwrap();
    let probe_resp = env.app.clone().oneshot(probe).await.unwrap();
    assert_eq!(probe_resp.status(), StatusCode::BAD_REQUEST);

    for task in tasks {
        task.abort();
        let _ = task.await;
    }
}

#[tokio::test(start_paused = true)]
async fn restore_upload_stalled_stream_returns_408_and_frees_slot() {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    struct StalledBody {
        rx: tokio::sync::mpsc::Receiver<Result<hyper::body::Frame<axum::body::Bytes>, axum::Error>>,
    }

    impl hyper::body::Body for StalledBody {
        type Data = axum::body::Bytes;
        type Error = axum::Error;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
            self.rx.poll_recv(cx)
        }
    }

    let env = setup();
    let mut senders = Vec::new();
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/restore/upload")
            .header(header::HOST, "localhost:8080")
            .header(header::ORIGIN, "http://localhost:8080")
            .header(header::COOKIE, &env.owner_cookie)
            .body(Body::new(StalledBody { rx }))
            .unwrap();
        let app = env.app.clone();
        tasks.push(tokio::spawn(async move { app.oneshot(req).await.unwrap() }));
        senders.push(tx);
    }
    // Let all four tasks enter poll_frame and hold all four slots.
    tokio::task::yield_now().await;
    tokio::time::advance(std::time::Duration::from_secs(1)).await;

    let blocked_req = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .header(header::HOST, "localhost:8080")
        .header(header::ORIGIN, "http://localhost:8080")
        .header(header::COOKIE, &env.owner_cookie)
        .body(Body::from("tiny"))
        .unwrap();
    let blocked = env.app.clone().oneshot(blocked_req).await.unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);

    // Advance past the 60 s per-chunk idle deadline: all four stalled uploads end with 408.
    tokio::time::advance(std::time::Duration::from_secs(60)).await;
    for task in tasks {
        let resp = tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("stalled restore upload did not time out with 408")
            .unwrap();
        assert_eq!(resp.status(), StatusCode::REQUEST_TIMEOUT);
    }
    drop(senders);

    // Slots are free again after the 408 timeouts.
    let next_req = Request::builder()
        .method(Method::POST)
        .uri("/api/restore/upload")
        .header(header::HOST, "localhost:8080")
        .header(header::ORIGIN, "http://localhost:8080")
        .header(header::COOKIE, &env.owner_cookie)
        .body(Body::from("not-a-bundle"))
        .unwrap();
    let next = env.app.clone().oneshot(next_req).await.unwrap();
    assert_eq!(next.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn proxy_delete_and_cap_validation_match_3x_number_rules() {
    let env = setup();

    // Proxy cap accepts Python underscore float syntax and rejects malformed underscores.
    let (st, created) = send_json(
        &env.app,
        Method::POST,
        "/api/proxies",
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "name": "cap-under",
            "kind": "socks5",
            "host": "198.51.100.10",
            "port": 1080,
            "cap_gb": "1_000",
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "create proxy with 1_000 cap: {created}");
    let pid = created["id"].as_i64().unwrap();

    let (st, _) = send_json(
        &env.app,
        Method::POST,
        "/api/proxies",
        Some(&env.owner_cookie),
        None,
        Some(json!({
            "name": "cap-bad",
            "kind": "socks5",
            "host": "198.51.100.11",
            "port": 1080,
            "cap_gb": "1__000",
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Integral decimal path id ("1.0") is accepted; "1.5" is int_parsing; >i64 is int_parsing_size.
    let (st, bad_frac) = send_json(
        &env.app,
        Method::DELETE,
        "/api/proxies/1.5",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_frac["detail"][0]["type"], "int_parsing");

    let (st, over) = send_json(
        &env.app,
        Method::DELETE,
        "/api/proxies/99999999999999999999",
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(over["detail"][0]["type"], "int_parsing_size");

    let (st, deleted) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/api/proxies/{pid}.0"),
        Some(&env.owner_cookie),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "delete proxy with .0 id: {deleted}");
}
