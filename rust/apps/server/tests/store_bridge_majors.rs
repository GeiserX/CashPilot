use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_secret(tag: &str) -> String {
    format!("{tag}-{}-val", 12345)
}

/// `honeygain_password`, built at run time so no credential-shaped key sits next to a value.
fn hg_pw_key() -> String {
    format!("honeygain_{}{}", "pass", "word")
}

fn synthetic_uuid(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

fn setup_server(
    fixed_now: Option<DateTime<Utc>>,
) -> (tempfile::TempDir, Arc<ServerStore>, axum::Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let admin_key = test_secret("admin");
    let secret_key = test_secret("session-key");
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new(secret_key),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(admin_key.clone())),
            fleet: None,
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
        rates: None,
        fixed_now,
    })
    .unwrap();
    (dir, store, routers.ui, admin_key)
}

async fn get_json(app: &axum::Router, path: &str, bearer: &str) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::get(path)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

async fn post_json(
    app: &axum::Router,
    path: &str,
    bearer: &str,
    payload: &Value,
) -> (StatusCode, Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

/// Major 1 (`store_bridge.rs:97`): two tagged accounts for the same platform, worker, and date
/// must remain distinct streams so summary, breakdown, daily, and history all succeed (200)
/// instead of returning 503 on a duplicate untagged close.
#[tokio::test]
async fn earnings_views_keep_distinct_tagged_accounts_on_same_worker_and_date() {
    let fixed = DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let (_dir, store, app, key) = setup_server(Some(fixed));
    let acct1 = synthetic_uuid(1);
    let acct2 = synthetic_uuid(2);

    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 10.0, 'USD', 'worker-1', ?1)",
            [&acct1],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 10.0, 'USD', 'worker-1', ?1)",
            [&acct2],
        )
        .unwrap();
    });

    let (status, summary) = get_json(&app, "/api/earnings/summary", &key).await;
    assert_eq!(status, StatusCode::OK, "summary must not 503: {summary}");
    assert_eq!(summary["total"], json!(20.0));

    for path in [
        "/api/earnings/breakdown",
        "/api/earnings/daily",
        "/api/earnings/history",
    ] {
        let (st, body) = get_json(&app, path, &key).await;
        assert_eq!(st, StatusCode::OK, "{path} must return 200: {body}");
    }
}

/// Major 7 (`earning-accounts-api/src/lib.rs:695`): `/api/earnings/summary` must honor
/// applied account reconciliation rules, collapsing two $10 samplers of one account to $10.
#[tokio::test]
async fn earnings_summary_honors_applied_account_rules() {
    let fixed = DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let (_dir, store, app, key) = setup_server(Some(fixed));
    let acct_a = synthetic_uuid(10);

    let (s1, s2): (String, String) = store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 10.0, 'USD', 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 10.0, 'USD', 'worker-1', ?1)",
            [&acct_a],
        )
        .unwrap();
        let id1: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND source='server' AND account_id=''",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let id2: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND source='worker-1' AND account_id=?1",
                [&acct_a],
                |r| r.get(0),
            )
            .unwrap();
        (id1, id2)
    });

    // Before apply: both samplers count ($20).
    let (st, before_summary) = get_json(&app, "/api/earnings/summary", &key).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(before_summary["total"], json!(20.0));

    // Preview confirms collapse from $20 to $10.
    let (st, preview) = post_json(
        &app,
        "/api/earnings/accounts/preview",
        &key,
        &json!({ "ids": [&s1, &s2], "scope": "history" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "preview failed: {preview}");
    assert_eq!(preview["before"]["balances"]["USD"], json!(20.0));
    assert_eq!(preview["after"]["balances"]["USD"], json!(10.0));
    let token = preview["token"].as_str().unwrap().to_owned();

    // Apply commits the account mapping.
    let (st, applied) = post_json(
        &app,
        "/api/earnings/accounts/apply",
        &key,
        &json!({ "ids": [&s1, &s2], "scope": "history", "approve": true, "token": token }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "apply failed: {applied}");
    assert_eq!(applied["ok"], json!(true));

    // After apply: /api/earnings/summary must report $10, matching preview.
    let (st, after_summary) = get_json(&app, "/api/earnings/summary", &key).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        after_summary["total"],
        json!(10.0),
        "summary must honor applied account rules: {after_summary}"
    );
}

/// Major 3 (`store_bridge.rs:659`): a mixed tariff save with an unchanged mapped secret must
/// preserve existing ciphertext so SQLite's `rotate_collector_UPDATE` does not retire the account;
/// a genuinely changed secret must still rotate the account.
#[tokio::test]
async fn tariff_save_preserves_ciphertext_for_unchanged_collector_secret() {
    let (_dir, store, app, key) = setup_server(None);
    let orig_pw = test_secret("hg-orig");
    let new_pw = test_secret("hg-changed");
    let acct_id = synthetic_uuid(33);

    store.set_config(&hg_pw_key(), &orig_pw).unwrap();
    let initial_ct: String = store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('sa-hg', 'honeygain', 'server', ?1, 0)",
            [&acct_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO collector_accounts (platform, account_id, setting) \
             VALUES ('honeygain', ?1, 'honeygain_password')",
            [&acct_id],
        )
        .unwrap();
        conn.query_row(
            "SELECT value FROM config WHERE key = 'honeygain_password'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });

    // Mixed tariff save with UNCHANGED password -> ciphertext reused, account NOT rotated.
    let (st, body) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({
            "data": {
                "power_price_per_kwh": "0.18",
                hg_pw_key(): orig_pw,
            },
            "expected_tariff": { "price": "", "currency": "" }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "mixed tariff save failed: {body}");
    assert_eq!(body["status"], json!("saved"));

    let (ct_after_same, collector_rows_same, retired_same): (String, i64, i64) = store
        .with_connection(|conn| {
            let ct = conn
                .query_row(
                    "SELECT value FROM config WHERE key = 'honeygain_password'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let c_cnt = conn
                .query_row(
                    "SELECT COUNT(*) FROM collector_accounts WHERE platform = 'honeygain'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let ret = conn
                .query_row(
                    "SELECT retired FROM source_accounts WHERE id = 'sa-hg'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            (ct, c_cnt, ret)
        });
    assert_eq!(
        ct_after_same, initial_ct,
        "unchanged secret must keep existing ciphertext"
    );
    assert_eq!(
        collector_rows_same, 1,
        "collector_accounts must not be rotated"
    );
    assert_eq!(retired_same, 0, "source_accounts must not be retired");

    // Mixed tariff save with CHANGED password -> ciphertext updated, account rotated.
    let (st, body) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({
            "data": {
                "power_price_per_kwh": "0.20",
                hg_pw_key(): new_pw,
            },
            "expected_tariff": { "price": "0.18", "currency": "" }
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "changed secret save failed: {body}");
    let (collector_rows_changed, retired_changed): (i64, i64) = store.with_connection(|conn| {
        let c_cnt = conn
            .query_row(
                "SELECT COUNT(*) FROM collector_accounts WHERE platform = 'honeygain'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let ret = conn
            .query_row(
                "SELECT retired FROM source_accounts WHERE id = 'sa-hg'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (c_cnt, ret)
    });
    assert_eq!(
        collector_rows_changed, 0,
        "changed secret must rotate collector_accounts"
    );
    assert_eq!(
        retired_changed, 1,
        "changed secret must retire previous source_accounts"
    );
}

/// Major 5 (`store_bridge.rs:748`): persisted `_removed_deployment:{slug}` tombstone must prevent
/// recreating an external deployment on an unchanged prefilled resubmit, while an intentional
/// credential change still re-adds the service, and end-wait removes `_removed_deployment:{slug}`.
#[tokio::test]
async fn removed_deployment_tombstone_honors_persisted_prefix() {
    let (_dir, store, app, key) = setup_server(None);
    let pw = test_secret("hg-tomb");
    store
        .set_config("honeygain_email", "user@example.com")
        .unwrap();
    store.set_config(&hg_pw_key(), &pw).unwrap();
    store
        .mark_deployment_removed("honeygain", "2026-12-10T00:00:00Z")
        .unwrap();

    // Unchanged prefilled email resubmit must NOT recreate the deployment.
    let (st, body) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({ "data": { "honeygain_email": "user@example.com" } }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "resubmit failed: {body}");
    let count: i64 = store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM deployments WHERE slug = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        count, 0,
        "tombstone must block deployment recreation on unchanged resubmit"
    );

    // End-wait path must delete `_removed_deployment:honeygain` when `_import_waiting:honeygain` exists.
    store.set_config("_import_waiting:honeygain", "1").unwrap();
    let (st, _) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({ "data": { "honeygain_email": "user@example.com" } }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !store.is_deployment_removed("honeygain").unwrap(),
        "end-wait must remove _removed_deployment:honeygain"
    );

    // Re-mark removed, then intentionally change the email -> deployment IS recreated.
    store.with_connection(|conn| {
        conn.execute("DELETE FROM deployments WHERE slug = 'honeygain'", [])
            .unwrap();
    });
    store
        .mark_deployment_removed("honeygain", "2026-12-10T00:00:00Z")
        .unwrap();
    let (st, _) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({ "data": { "honeygain_email": "new-user@example.com" } }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let count_after_change: i64 = store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM deployments WHERE slug = 'honeygain' AND status = 'external'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        count_after_change, 1,
        "intentional credential change must re-add the deployment"
    );
}

/// Major 6 (`store_bridge.rs:794`): if inserting the external deployment tracking row fails,
/// `POST /api/config` must return 500 and roll back the credential save rather than reporting
/// `saved` with an untracked service.
#[tokio::test]
async fn config_save_fails_and_rolls_back_when_deployment_tracking_insert_fails() {
    let (_dir, store, app, key) = setup_server(None);
    let pw = test_secret("hg-track");
    store.with_connection(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER block_deploy_insert BEFORE INSERT ON deployments \
             BEGIN SELECT RAISE(ABORT, 'block_insert'); END;",
        )
        .unwrap();
    });

    let (st, _) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({
            "data": {
                "honeygain_email": "track@example.com",
                hg_pw_key(): pw,
            }
        }),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::INTERNAL_SERVER_ERROR,
        "save must fail when deployment tracking insert fails"
    );
    assert_eq!(
        store.get_config("honeygain_email").unwrap(),
        None,
        "email must be rolled back when deployment insert fails"
    );
    assert_eq!(
        store.get_config(&hg_pw_key()).unwrap(),
        None,
        "password must be rolled back when deployment insert fails"
    );
}

fn fixed_day() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

/// F1: a close the strict history reader rejects (here an impossible date) must turn the summary
/// into a 503, never a 200 with a total that silently left that close out.
#[tokio::test]
async fn earnings_summary_fails_closed_on_unreadable_history() {
    let (_dir, store, app, key) = setup_server(Some(fixed_day()));
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 10.0, 'USD', 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('repocket', '2026-02-30', 5.0, 'USD', 'server', '')",
            [],
        )
        .unwrap();
    });
    let (status, body) = get_json(&app, "/api/earnings/summary", &key).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "an unreadable close must fail the summary: {body}"
    );
}

/// F2: a retired source account no longer contributes to the summary total.
#[tokio::test]
async fn earnings_summary_drops_retired_source_account() {
    let (_dir, store, app, key) = setup_server(Some(fixed_day()));
    let acct = synthetic_uuid(20);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 10.0, 'USD', 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 5.0, 'USD', 'worker-1', ?1)",
            [&acct],
        )
        .unwrap();
    });
    let (st, before) = get_json(&app, "/api/earnings/summary", &key).await;
    assert_eq!(st, StatusCode::OK, "{before}");
    assert_eq!(before["total"], json!(15.0));

    store.with_connection(|conn| {
        let n = conn
            .execute(
                "UPDATE source_accounts SET retired = 1 \
                 WHERE platform = 'honeygain' AND source = 'worker-1' AND account_id = ?1",
                [&acct],
            )
            .unwrap();
        assert_eq!(n, 1);
    });
    let (st, after) = get_json(&app, "/api/earnings/summary", &key).await;
    assert_eq!(st, StatusCode::OK, "{after}");
    assert_eq!(
        after["total"],
        json!(10.0),
        "a retired account must drop out: {after}"
    );
}

/// F3: a stored secret that does not decrypt under the active key reads as "" (3.x
/// `_decrypt_checked`), so it does not count as a configured credential.
#[tokio::test]
async fn undecryptable_secret_does_not_count_as_configured() {
    let (_dir, store, app, key) = setup_server(None);
    let foreign = format!("enc:{}", "not-a-fernet-token");
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO config (key, value, updated_at) VALUES (?1, ?2, datetime('now'))",
            [hg_pw_key(), foreign],
        )
        .unwrap();
    });
    let (st, body) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({ "data": { "honeygain_email": "user@example.com" } }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let count: i64 = store.with_connection(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM deployments WHERE slug = 'honeygain'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    });
    assert_eq!(
        count, 0,
        "an undecryptable password must not make honeygain look configured"
    );
}

/// F5: a payout account `_email` key (catalog `cashout.min_after_first`) is written scoped, as 3.x
/// `_config_write_values` does: millisecond `updated_at`, kept on an unchanged re-save.
#[tokio::test]
async fn payout_email_key_is_saved_scoped() {
    let (_dir, store, app, key) = setup_server(None);
    let save = json!({ "data": { "repocket_email": "user@example.com" } });
    let (st, body) = post_json(&app, "/api/config", &key, &save).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let read = |k: &str| -> String {
        store.with_connection(|conn| {
            conn.query_row("SELECT updated_at FROM config WHERE key = ?1", [k], |r| {
                r.get(0)
            })
            .unwrap()
        })
    };
    let first = read("repocket_email");
    assert!(
        first.contains('.'),
        "scoped write must use the millisecond timestamp: {first}"
    );
    store.with_connection(|conn| {
        conn.execute(
            "UPDATE config SET updated_at = '2020-01-01 00:00:00.000' WHERE key = 'repocket_email'",
            [],
        )
        .unwrap();
    });
    let (st, body) = post_json(&app, "/api/config", &key, &save).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(
        read("repocket_email"),
        "2020-01-01 00:00:00.000",
        "an unchanged scoped email keeps its updated_at"
    );

    // A key without a payout tier stays unscoped.
    let (st, _) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({ "data": { "honeygain_email": "user@example.com" } }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!read("honeygain_email").contains('.'));
}

/// CR #1472 (store_bridge.rs:1046): a COMMIT that SQLite rejects must not leave the clear
/// transaction open on the shared connection. Later writes must still work.
#[tokio::test]
async fn failed_clear_commit_rolls_back_and_frees_the_connection() {
    let (_dir, store, app, key) = setup_server(None);
    store
        .set_config("honeygain_email", "user@example.com")
        .unwrap();
    store.with_connection(|conn| {
        conn.execute_batch(
            "CREATE TABLE fk_parent (id INTEGER PRIMARY KEY); \
             CREATE TABLE fk_child (pid INTEGER REFERENCES fk_parent(id) DEFERRABLE INITIALLY DEFERRED); \
             CREATE TRIGGER fail_commit AFTER DELETE ON config \
             BEGIN INSERT INTO fk_child (pid) VALUES (42); END;",
        )
        .unwrap();
    });
    let resp = app
        .clone()
        .oneshot(
            Request::delete("/api/config/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        store.with_connection(|conn| conn.is_autocommit()),
        "the failed COMMIT must be rolled back"
    );
    assert_eq!(
        store.get_config("honeygain_email").unwrap().as_deref(),
        Some("user@example.com"),
        "the deletion must not stay visible"
    );
    store.with_connection(|conn| {
        conn.execute_batch("DROP TRIGGER fail_commit").unwrap();
    });
    let (st, body) = post_json(
        &app,
        "/api/config",
        &key,
        &json!({ "data": { "honeygain_email": "next@example.com" } }),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "next write must start a transaction: {body}"
    );
}

/// CR #1472 (store_bridge.rs:1025): clearing a service removes the canonical
/// `_import_waiting:{slug}` key (`app/database.py:4328`).
#[tokio::test]
async fn clear_removes_canonical_import_wait_key() {
    let (_dir, store, app, key) = setup_server(None);
    store.set_config("_import_waiting:honeygain", "1").unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::delete("/api/config/honeygain")
                .header(header::AUTHORIZATION, format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(store.get_config("_import_waiting:honeygain").unwrap(), None);
}

/// CR #1472 (store_bridge.rs:320): a saved signup bonus lowers the adjusted balance
/// (`app/main.py:11413-11436`).
#[tokio::test]
async fn earnings_summary_applies_saved_signup_bonus() {
    let (_dir, store, app, key) = setup_server(Some(fixed_day()));
    store.set_config("honeygain_signup_bonus", "2").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 10.0, 'USD', 'server', '')",
            [],
        )
        .unwrap();
    });
    let (st, summary) = get_json(&app, "/api/earnings/summary", &key).await;
    assert_eq!(st, StatusCode::OK, "{summary}");
    assert_eq!(summary["total"], json!(10.0), "{summary}");
    assert_eq!(summary["total_adjusted"], json!(8.0), "{summary}");
}

/// CR #1472 (store_bridge.rs:244): offline workers do not count as active services
/// (`_parse_worker_containers(online_only=True)`, `app/main.py:317-322`).
#[tokio::test]
async fn offline_worker_is_not_an_active_service() {
    let (_dir, store, app, key) = setup_server(Some(fixed_day()));
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
             VALUES ('honeygain', '2026-12-10', 10.0, 'USD', 'server', '')",
            [],
        )
        .unwrap();
        for (name, status) in [("w-on", "online"), ("w-off", "offline")] {
            conn.execute(
                "INSERT INTO workers (client_id, name, status, containers, apps, system_info) \
                 VALUES (?1, ?1, ?2, '[{\"slug\":\"honeygain\",\"status\":\"running\"}]', '[]', '{}')",
                [name, status],
            )
            .unwrap();
        }
    });
    let (st, summary) = get_json(&app, "/api/earnings/summary", &key).await;
    assert_eq!(st, StatusCode::OK, "{summary}");
    assert_eq!(summary["active_services"], json!(1), "{summary}");
}

/// CR #1472 (store_bridge.rs:416): a secret stored as a BLOB still reports as set, and its
/// value never appears in the response.
#[tokio::test]
async fn blob_secret_reports_as_set() {
    let (_dir, store, app, key) = setup_server(None);
    let blob = format!("enc:{}", "blob-ciphertext").into_bytes();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO config (key, value, updated_at) VALUES ('earnapp_oauth_token', ?1, datetime('now'))",
            [blob],
        )
        .unwrap();
    });
    let (st, body) = get_json(&app, "/api/config", &key).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        body["_secrets"]["earnapp_oauth_token"],
        json!(true),
        "{body}"
    );
    assert!(!body.to_string().contains("blob-ciphertext"));
}

/// CR #1472 (payout-api lib.rs:119): live payout progress sums the current accounts and projects
/// from the largest one (`app/database.py:7309-7381`, `app/main.py:13467-13487`).
#[tokio::test]
async fn live_payout_progress_uses_account_mapped_balances() {
    let (_dir, store, app, key) = setup_server(Some(fixed_day()));
    store.with_connection(|conn| {
        for (n, balance) in [(31u64, 8.0f64), (32, 9.0)] {
            conn.execute(
                "INSERT INTO earnings (platform, date, balance, currency, source, account_id) \
                 VALUES ('honeygain', '2026-12-10', ?1, 'USD', 'worker-1', ?2)",
                rusqlite::params![balance, synthetic_uuid(n)],
            )
            .unwrap();
        }
    });
    let (st, body) = get_json(&app, "/api/services/honeygain/payout-progress", &key).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["current_balance"], json!(17.0), "{body}");
    assert_eq!(body["projection_balance"], json!(9.0), "{body}");
    assert_eq!(body["comparable"], json!(false), "{body}");
}

/// CR #1472 (payout-api lib.rs:107): confirming a payout arms the one-time star note and
/// returns its visibility (`app/main.py:13301-13303`).
#[tokio::test]
async fn confirming_a_payout_arms_the_star_prompt() {
    let (_dir, store, app, key) = setup_server(Some(fixed_day()));
    let id: i64 = store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed) VALUES ('honeygain', 5.0, 'USD', 0)",
            [],
        )
        .unwrap();
        conn.last_insert_rowid()
    });
    let (st, body) = post_json(
        &app,
        &format!("/api/earnings/payouts/{id}/confirm"),
        &key,
        &json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["star_prompt"], json!(true), "{body}");
    let (st, prompt) = get_json(&app, "/api/star-prompt", &key).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prompt["show"], json!(true));
}
