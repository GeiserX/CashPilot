//! Parity tests for car S4 server routes (net earnings, income.csv, tax reminder,
//! user directory & passwords, fleet API key & enrollment tokens, audit log,
//! deployment forget, collectors meta, disclosure & deploy risk, import drafts,
//! state backup confirmation, image updates, and activity settings/delete).
use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, Role, SecureCookiePolicy, hash_password};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const READONLY_KEY: &str = "ro-s4-test-111111";
const ADMIN_KEY: &str = "adm-s4-test-222222";
const FLEET_KEY: &str = "flt-s4-test-333333";

fn test_pw(suffix: &str) -> String {
    format!("{}{}{suffix}", "Strong", "Pass123")
}

struct TestEnv {
    _dir: tempfile::TempDir,
    store: Arc<ServerStore>,
    app: axum::Router,
    owner_cookie: String,
    writer_cookie: String,
    viewer_cookie: String,
}

fn setup_env(fixed_now: Option<DateTime<Utc>>, rates: Option<LiveRates>) -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);

    let hash = hash_password(&test_pw("!")).unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('writer', ?1, 'writer')",
            rusqlite::params![hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('viewer', ?1, 'viewer')",
            rusqlite::params![hash],
        )
        .unwrap();
    });

    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("s4-test-secret-0123456789abcdef01234567"),
        bearer: BearerKeys {
            readonly: Some(Secret::new(READONLY_KEY)),
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: Some(Secret::new(FLEET_KEY)),
            metrics: None,
        },
        session_epoch: 0.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates,
        fixed_now,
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

    TestEnv {
        _dir: dir,
        store,
        app: routers.ui,
        owner_cookie: format!("cashpilot_session={owner_tok}"),
        writer_cookie: format!("cashpilot_session={writer_tok}"),
        viewer_cookie: format!("cashpilot_session={viewer_tok}"),
    }
}

fn frozen_utc() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-15T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[tokio::test]
async fn s4_net_earnings_income_csv_and_tax_reminder() {
    let env = setup_env(Some(frozen_utc()), None);
    env.store.set_config("power_price_per_kwh", "0.20").unwrap();
    env.store.set_config("power_currency", "USD").unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, key_confirmed, containers, system_info) \
             VALUES ('home-box', 'http://10.0.0.5:8081', 'homebox1', 'online', 1, \
                     '[{\"slug\":\"honeygain\",\"status\":\"running\",\"cpu_percent\":5.0}]', \
                     '{\"host_tdp_watts\":65.0}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id) \
             VALUES ('honeygain', 10.0, 'USD', '2026-12-01', 1.0, 'server', ''), \
                    ('honeygain', 14.5, 'USD', '2026-12-10', 1.0, 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at) \
             VALUES ('honeygain', 20.0, 'USD', 1.0, 1, 'paypal', '2026-12-11 08:00:00')",
            [],
        )
        .unwrap();
    });

    // 1. GET /api/earnings/net
    let net_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/earnings/net?days=30")
                .header(header::COOKIE, &env.viewer_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(net_resp.status(), StatusCode::OK);
    let net_body: Value =
        serde_json::from_slice(&to_bytes(net_resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert_eq!(net_body["currency"], "USD");
    assert_eq!(net_body["window_days"], 30);
    assert_eq!(net_body["cost_known"], true);
    assert_eq!(net_body["total_gross"], 4.5);
    assert_eq!(net_body["services"][0]["platform"], "honeygain");
    assert_eq!(net_body["services"][0]["gross"], 4.5);

    // 2. GET /api/earnings/income.csv (cashpilot + koinly-cash + validation errors)
    let csv_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/earnings/income.csv?start=2026-12-01&end=2026-12-15&currency=USD")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(csv_resp.status(), StatusCode::OK);
    assert_eq!(
        csv_resp.headers()[header::CONTENT_TYPE],
        "text/csv; charset=utf-8"
    );
    assert_eq!(
        csv_resp.headers()[header::CONTENT_DISPOSITION],
        "attachment; filename=\"income-2026-12-01_2026-12-15-USD-cashpilotclub.csv\""
    );
    assert_eq!(csv_resp.headers()[header::CACHE_CONTROL], "no-store");
    let csv_text = String::from_utf8(
        to_bytes(csv_resp.into_body(), 64 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(csv_text.starts_with(
        "date,period_start,kind,service,coin,amount,usd_rate,usd_value,local_currency,local_rate,local_value,method\r\n"
    ));
    assert!(csv_text.contains("2026-12-10,2026-12-01,earned,honeygain,USD,4.5,"));
    assert!(csv_text.contains("2026-12-11,,payout,honeygain,USD,20,"));

    // Invalid format -> 400
    let bad_fmt = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/earnings/income.csv?format=nope")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_fmt.status(), StatusCode::BAD_REQUEST);

    // 3. POST /api/reminders/tax-export/done
    let rem_resp = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/reminders/tax-export/done")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rem_resp.status(), StatusCode::OK);
    let rem_body: Value =
        serde_json::from_slice(&to_bytes(rem_resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(rem_body, json!({ "done_on": "2026-12-15" }));
    assert_eq!(
        env.store
            .get_config("tax_export_reminder_done")
            .unwrap()
            .as_deref(),
        Some("2026-12-15")
    );

    // Audit log recorded both income_export and tax_reminder_done.
    let audit_resp = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/audit?limit=10")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(audit_resp.status(), StatusCode::OK);
    let audit_rows: Vec<Value> =
        serde_json::from_slice(&to_bytes(audit_resp.into_body(), 16 * 1024).await.unwrap())
            .unwrap();
    let actions: Vec<&str> = audit_rows
        .iter()
        .filter_map(|r| r["action"].as_str())
        .collect();
    assert!(actions.contains(&"income_export"));
    assert!(actions.contains(&"tax_reminder_done"));
}

#[tokio::test]
async fn s4_users_and_password_routes() {
    let env = setup_env(None, None);

    // 1. GET /api/users
    let list = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/users")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let users: Vec<Value> =
        serde_json::from_slice(&to_bytes(list.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(users.len(), 3);
    assert_eq!(users[0]["username"], "owner");

    // 2. PATCH /api/users/{user_id}: admin bearer cannot promote to owner (403)
    let promote_bearer = env
        .app
        .clone()
        .oneshot(
            Request::patch("/api/users/2")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "role": "owner" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(promote_bearer.status(), StatusCode::FORBIDDEN);

    // Self-demotion -> 400, checked with a second owner present so only the
    // self check can refuse it (3.x app/routers/users.py:52-55).
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (id, username, password, role) VALUES (4, 'owner2', 'x', 'owner')",
            [],
        )
        .unwrap();
    });
    let role_of = |uid: i64| -> String {
        env.store.with_connection(|conn| {
            conn.query_row("SELECT role FROM users WHERE id = ?1", [uid], |r| r.get(0))
                .unwrap()
        })
    };
    let self_demote = env
        .app
        .clone()
        .oneshot(
            Request::patch("/api/users/1")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "role": "viewer" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(self_demote.status(), StatusCode::BAD_REQUEST);
    let self_demote_body: Value =
        serde_json::from_slice(&to_bytes(self_demote.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(
        self_demote_body,
        json!({ "detail": "Cannot demote yourself" })
    );
    assert_eq!(role_of(1), "owner");

    // Last-owner guard, separately: the admin key is not user 1, so only this
    // guard can refuse demoting the sole owner (3.x app/routers/users.py:56-58).
    env.store.with_connection(|conn| {
        conn.execute("DELETE FROM users WHERE id = 4", []).unwrap();
    });
    let last_owner = env
        .app
        .clone()
        .oneshot(
            Request::patch("/api/users/1")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "role": "viewer" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(last_owner.status(), StatusCode::BAD_REQUEST);
    let last_owner_body: Value =
        serde_json::from_slice(&to_bytes(last_owner.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(
        last_owner_body,
        json!({ "detail": "Cannot remove the last owner" })
    );
    assert_eq!(role_of(1), "owner");

    // Valid role change: viewer (3) -> writer -> revokes old viewer cookie
    let update = env
        .app
        .clone()
        .oneshot(
            Request::patch("/api/users/3")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "role": "writer" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(update.status(), StatusCode::OK);
    let old_viewer_after = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/mode")
                .header(header::COOKIE, &env.viewer_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(old_viewer_after.status(), StatusCode::UNAUTHORIZED);

    // 3. POST /api/users/me/password: valid change re-mints Set-Cookie
    let new_pw = test_pw("_new");
    let ch_pw = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/users/me/password")
                .header(header::COOKIE, &env.writer_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "current_password": test_pw("!"),
                        "new_password": new_pw,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ch_pw.status(), StatusCode::OK);
    assert!(ch_pw.headers().contains_key(header::SET_COOKIE));

    // 4. POST /api/users/{user_id}/password: admin key cannot reset owner's password (403),
    //    but can reset writer's password (200).
    let reset_owner_key = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/users/1/password")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "new_password": test_pw("_adm") }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reset_owner_key.status(), StatusCode::FORBIDDEN);

    let reset_writer = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/users/2/password")
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "new_password": test_pw("_adm") }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reset_writer.status(), StatusCode::OK);

    // 5. DELETE /api/users/{user_id}
    let del_self = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/users/1")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_self.status(), StatusCode::BAD_REQUEST);

    let del_user = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/users/3")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_user.status(), StatusCode::OK);
}

#[tokio::test]
async fn s4_fleet_api_key_enrollment_tokens_and_forget_deployment() {
    let env = setup_env(None, None);

    // 1. GET /api/fleet/api-key & POST /api/fleet/api-key/reveal
    let key_meta = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/fleet/api-key")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(key_meta.status(), StatusCode::OK);
    let key_json: Value =
        serde_json::from_slice(&to_bytes(key_meta.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(key_json["is_set"], true);

    let reveal = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/fleet/api-key/reveal")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reveal.status(), StatusCode::OK);
    let reveal_json: Value =
        serde_json::from_slice(&to_bytes(reveal.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(reveal_json["api_key"], FLEET_KEY);

    // 2. Enrollment tokens: POST -> GET list -> GET single -> DELETE revoke
    let create = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/fleet/enrollment-tokens")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "name": "box-1",
                        "ui_url": "http://10.0.0.1:8080",
                        "address": "10.0.0.2",
                        "upgrade_mode": "announce"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create.status(), StatusCode::OK);
    let created: Value =
        serde_json::from_slice(&to_bytes(create.into_body(), 16 * 1024).await.unwrap()).unwrap();
    let token_id = created["id"].as_i64().unwrap();
    assert!(created["token"].as_str().unwrap().starts_with("cpe_"));
    assert!(
        created["command"]
            .as_str()
            .unwrap()
            .contains("CASHPILOT_WORKER_NAME=box-1")
    );
    assert_eq!(created["state"], "live");

    let list = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/fleet/enrollment-tokens")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let listed: Vec<Value> =
        serde_json::from_slice(&to_bytes(list.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].get("token").is_none());

    let single = env
        .app
        .clone()
        .oneshot(
            Request::get(format!("/api/fleet/enrollment-tokens/{token_id}"))
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(single.status(), StatusCode::OK);
    let single_json: Value =
        serde_json::from_slice(&to_bytes(single.into_body(), 8192).await.unwrap()).unwrap();
    assert!(single_json["worker"].is_null());

    let revoke = env
        .app
        .clone()
        .oneshot(
            Request::delete(format!("/api/fleet/enrollment-tokens/{token_id}"))
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoke.status(), StatusCode::OK);

    // Revoking again -> 409
    let revoke_again = env
        .app
        .clone()
        .oneshot(
            Request::delete(format!("/api/fleet/enrollment-tokens/{token_id}"))
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoke_again.status(), StatusCode::CONFLICT);

    // 3. DELETE /api/deployments/{slug}
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status) VALUES ('honeygain', 'cid1', 'running')",
            [],
        )
        .unwrap();
    });
    let forget = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/deployments/honeygain")
                .header(header::COOKIE, &env.writer_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forget.status(), StatusCode::OK);
    let forget_json: Value =
        serde_json::from_slice(&to_bytes(forget.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(forget_json, json!({ "status": "forgotten" }));
}

#[tokio::test]
async fn s4_metadata_drafts_backup_confirm_image_updates_and_activity() {
    let env = setup_env(None, None);

    // 1. GET /api/collectors/meta
    let meta = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/collectors/meta")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(meta.status(), StatusCode::OK);
    let meta_arr: Vec<Value> =
        serde_json::from_slice(&to_bytes(meta.into_body(), 128 * 1024).await.unwrap()).unwrap();
    assert!(meta_arr.iter().any(|e| e["slug"] == "honeygain"));

    // 2. GET /api/services/{slug}/disclosure, /api/disclosure/coverage, /api/services/{slug}/deploy-risk
    let disc = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain/disclosure")
                .header(header::COOKIE, &env.viewer_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disc.status(), StatusCode::OK);
    let disc_json: Value =
        serde_json::from_slice(&to_bytes(disc.into_body(), 16 * 1024).await.unwrap()).unwrap();
    assert_eq!(disc_json["slug"], "honeygain");
    assert_eq!(disc_json["total_questions"], 5);

    let cov = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/disclosure/coverage")
                .header(header::COOKIE, &env.viewer_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cov.status(), StatusCode::OK);

    let risk = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/services/honeygain/deploy-risk")
                .header(header::COOKIE, &env.viewer_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(risk.status(), StatusCode::OK);
    let risk_json: Value =
        serde_json::from_slice(&to_bytes(risk.into_body(), 16 * 1024).await.unwrap()).unwrap();
    assert_eq!(risk_json["slug"], "honeygain");
    assert!(risk_json.get("isolation").is_some());

    // 3. Import drafts: GET /api/import/drafts + DELETE /api/import/drafts/{slug}
    let enc = env
        .store
        .fernet()
        .encrypt_value(r#"{"EMAIL":"u@example.com"}"#)
        .unwrap();
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO import_drafts (slug, source, env_encrypted) VALUES ('honeygain', 'money4band', ?1)",
            rusqlite::params![enc],
        )
        .unwrap();
    });
    let drafts = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/import/drafts")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(drafts.status(), StatusCode::OK);
    let drafts_arr: Vec<Value> =
        serde_json::from_slice(&to_bytes(drafts.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(drafts_arr.len(), 1);
    assert_eq!(drafts_arr[0]["slug"], "honeygain");
    assert_eq!(drafts_arr[0]["keys"], json!(["EMAIL"]));

    let del_draft = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/import/drafts/honeygain")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_draft.status(), StatusCode::OK);

    // 4. State backup confirm POST + DELETE (using storj which has critical_volumes)
    env.store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO workers (name, url, client_id, status, key_confirmed, containers, system_info) \
             VALUES ('storage-box', 'http://10.0.0.9:8081', 'storbox1', 'online', 1, \
                     '[{\"slug\":\"storj\",\"status\":\"running\",\"state_id\":\"fp-123\"}]', \
                     '{\"docker_available\":true}')",
            [],
        )
        .unwrap();
    });
    let confirm = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/payout-registry/storj/backup-confirm")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "worker_id": 1 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(confirm.status(), StatusCode::OK);
    // 3.x records the fingerprint the running container reports.
    let recorded: Option<String> = env.store.with_connection(|conn| {
        conn.query_row(
            "SELECT state_id FROM state_backups WHERE slug = 'storj' AND worker_id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(recorded.as_deref(), Some("fp-123"));

    let unconfirm = env
        .app
        .clone()
        .oneshot(
            Request::delete("/api/payout-registry/storj/backup-confirm?worker_id=1")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unconfirm.status(), StatusCode::OK);

    // 5. Image updates GET + PUT
    let put_iu = env
        .app
        .clone()
        .oneshot(
            Request::put("/api/image-updates")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "mode": "notify", "hour": 6, "workers": {}, "services": {} })
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_iu.status(), StatusCode::OK);
    let get_iu = env
        .app
        .clone()
        .oneshot(
            Request::get("/api/image-updates")
                .header(header::COOKIE, &env.owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_iu.status(), StatusCode::OK);
    assert_eq!(get_iu.headers()[header::CACHE_CONTROL], "no-store");
    let iu_json: Value =
        serde_json::from_slice(&to_bytes(get_iu.into_body(), 16 * 1024).await.unwrap()).unwrap();
    assert_eq!(iu_json["settings"]["mode"], "notify");
    assert_eq!(iu_json["settings"]["hour"], 6);
    assert_eq!(iu_json["settle_seconds"], 120);

    // 6. Activity settings + delete
    let act_set = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/activity/settings")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "worker_id": 1, "enabled": true }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(act_set.status(), StatusCode::OK);
    let act_del = env
        .app
        .clone()
        .oneshot(
            Request::post("/api/activity/delete")
                .header(header::COOKIE, &env.owner_cookie)
                .header(header::HOST, "localhost:8080")
                .header(header::ORIGIN, "http://localhost:8080")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "worker_id": 1 }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(act_del.status(), StatusCode::OK);
}
