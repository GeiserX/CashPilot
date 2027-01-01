use std::sync::Arc;

use axum::{
    Extension,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_earning_accounts_api::routes;
use cashpilot_server_auth::{AuthMethod, Principal, Role};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::{Value, json};
use tower::ServiceExt;

fn owner(uid: i64) -> Principal {
    Principal {
        uid,
        username: format!("owner-{uid}"),
        role: Role::Owner,
        method: AuthMethod::Session,
    }
}

#[tokio::test]
async fn list_preview_apply_and_conflict_on_stale_or_wrong_owner() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES ('s1', 'honeygain', 'server', '', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) VALUES ('s2', 'honeygain', 'worker-1', 'acct-a', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) VALUES ('honeygain', '2026-12-01', 10.0, 'USD', 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, date, balance, currency, source, account_id) VALUES ('honeygain', '2026-12-01', 10.0, 'USD', 'worker-1', 'acct-a')",
            [],
        )
        .unwrap();
    });

    let secret = Secret::new("accounts-preview-secret");
    let app = routes(store.clone(), &secret).layer(Extension(owner(1)));

    // 1. GET /api/earnings/accounts returns both streams.
    let resp = app
        .clone()
        .oneshot(
            Request::get("/api/earnings/accounts")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(body["accounts"].as_array().unwrap().len(), 2);

    // 2. POST /api/earnings/accounts/preview produces a signed token and shows collapsed balance.
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/earnings/accounts/preview")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"ids":["s1","s2"],"scope":"history"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let preview: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 16384).await.unwrap()).unwrap();
    let token = preview["token"].as_str().unwrap().to_owned();
    assert_eq!(preview["before"]["balances"]["USD"], json!(20.0));
    assert_eq!(preview["after"]["balances"]["USD"], json!(10.0));
    assert_eq!(preview["effective_date"], json!("2026-12-01"));

    // 3. Cross-owner replay gets 409 Conflict.
    let other_owner_app = routes(store.clone(), &secret).layer(Extension(owner(2)));
    let resp = other_owner_app
        .oneshot(
            Request::post("/api/earnings/accounts/apply")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids":["s1","s2"],"scope":"history","approve":true,"token":token})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // 4. approve=false gets 422.
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/earnings/accounts/apply")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids":["s1","s2"],"scope":"history","approve":false,"token":token})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 5. Valid apply succeeds and writes account_rules.
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/earnings/accounts/apply")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids":["s1","s2"],"scope":"history","approve":true,"token":token})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let applied: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(applied, json!({"ok": true}));

    // 6. Replaying the same token after state mutated gets 409 Conflict.
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/earnings/accounts/apply")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids":["s1","s2"],"scope":"history","approve":true,"token":token})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn preview_honors_earned_counter_retired_accounts_and_exchange_rate_pricing() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store.with_connection(|conn| {
        // Active stream s_active with a settlement drop on day 2 where `earned` counter rose by 3.0 MYST
        // while `balance` dropped from 10.0 to 2.0 (at fx_rate_usd = 0.25 -> $0.75 accrued!).
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('s_active', 'mysterium', 'server', 'acct-1', 0)",
            [],
        )
        .unwrap();
        // Retired stream s_retired: must NOT appear in `before.balances` (current=true filters a.retired=0).
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('s_retired', 'mysterium', 'worker-old', 'acct-old', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, earned, source, account_id) \
             VALUES ('mysterium', 10.0, 'MYST', '2026-04-01', 0.25, 100.0, 'server', 'acct-1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, earned, source, account_id) \
             VALUES ('mysterium', 2.0, 'MYST', '2026-04-02', 0.25, 103.0, 'server', 'acct-1')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, earned, source, account_id) \
             VALUES ('mysterium', 50.0, 'MYST', '2026-04-01', 0.25, 50.0, 'worker-old', 'acct-old')",
            [],
        )
        .unwrap();
    });

    let secret = Secret::new("preview-parity-secret");
    let app = routes(store.clone(), &secret).layer(Extension(owner(1)));

    let resp = app
        .oneshot(
            Request::post("/api/earnings/accounts/preview")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids": ["s_active", "s_retired"], "scope": "history"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();

    // Before: retired stream's 50.0 MYST MUST NOT be in current balances (only s_active's 2.0 MYST).
    assert_eq!(
        body["before"]["balances"]["MYST"].as_f64(),
        Some(2.0),
        "retired account must be excluded from current balances: {body}"
    );
    // Earned counter rose 100 -> 103 (+3.0 MYST) even though balance dropped 10 -> 2.
    assert_eq!(
        body["before"]["accrued_native"]["MYST"].as_f64(),
        Some(3.0),
        "accrued_native must use `earned` counter across settlement drop: {body}"
    );
    assert!(
        (body["before"]["accrued_usd"].as_f64().unwrap_or(0.0) - 0.75).abs() < 1e-6,
        "accrued_usd must be 3.0 * 0.25 = 0.75: {body}"
    );
    assert_eq!(body["before"]["unpriced"], json!([]));
}

#[tokio::test]
async fn preview_allocates_confirmed_payout_once_across_streams() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('s1', 'honeygain', 'server', 'acct-1', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('s2', 'honeygain', 'worker-1', 'acct-2', 0)",
            [],
        )
        .unwrap();
        for (date, bal, src, acct) in [
            ("2026-12-01", 19.75, "server", "acct-1"),
            ("2026-12-02", 0.0, "server", "acct-1"),
            ("2026-12-01", 5.0, "worker-1", "acct-2"),
            ("2026-12-02", 5.5, "worker-1", "acct-2"),
        ] {
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
                 VALUES ('honeygain', ?1, 'USD', ?2, ?3, ?4)",
                rusqlite::params![bal, date, src, acct],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at) \
             VALUES ('honeygain', 20.0, 'USD', 1, 'paypal', '2026-12-02 10:00:00')",
            [],
        )
        .unwrap();
    });

    let secret = Secret::new("preview-payout-secret");
    let app = routes(store.clone(), &secret).layer(Extension(owner(1)));
    let resp = app
        .oneshot(
            Request::post("/api/earnings/accounts/preview")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids": ["s1", "s2"], "scope": "history"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    // Before linking: s1 recovers 0.25 around the 20.00 payout, s2 earns 0.50 -> 0.75 total (never 20.75).
    assert!(
        (body["before"]["accrued_usd"].as_f64().unwrap_or(0.0) - 0.75).abs() < 1e-6,
        "before.accrued_usd should be 0.75: {body}"
    );
}

#[tokio::test]
async fn preview_preserves_ledger_server_tie_break() {
    // Finding #7: worker stream sorts first by registry ID ('a_worker' < 'z_server') with rate 2;
    // server stream has rate 1. Both drop EUR 19.75 -> 0.00 with one 20 EUR payout.
    // Ledger prefers server, so accrued_usd must be 0.25 (not 0.50).
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('a_worker', 'honeygain', 'worker-1', '00000000-0000-4000-8000-000000000001', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('z_server', 'honeygain', 'server', '00000000-0000-4000-8000-000000000002', 0)",
            [],
        )
        .unwrap();
        for (date, bal, rate, src, acct) in [
            ("2026-12-01", 19.75, 2.0, "worker-1", "00000000-0000-4000-8000-000000000001"),
            ("2026-12-02", 0.0, 2.0, "worker-1", "00000000-0000-4000-8000-000000000001"),
            ("2026-12-01", 19.75, 1.0, "server", "00000000-0000-4000-8000-000000000002"),
            ("2026-12-02", 0.0, 1.0, "server", "00000000-0000-4000-8000-000000000002"),
        ] {
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, fx_rate_usd, date, source, account_id) \
                 VALUES ('honeygain', ?1, 'EUR', ?2, ?3, ?4, ?5)",
                rusqlite::params![bal, rate, date, src, acct],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at) \
             VALUES ('honeygain', 20.0, 'EUR', 1, 'paypal', '2026-12-02 10:00:00')",
            [],
        )
        .unwrap();
    });

    let secret = Secret::new("preview-tie-secret");
    let app = routes(store.clone(), &secret).layer(Extension(owner(1)));
    let resp = app
        .oneshot(
            Request::post("/api/earnings/accounts/preview")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids": ["a_worker", "z_server"], "scope": "history"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert!(
        (body["before"]["accrued_usd"].as_f64().unwrap_or(-1.0) - 0.25).abs() < 1e-6,
        "server tie-break must yield 0.25 USD, got: {body}"
    );
}

#[tokio::test]
async fn preview_token_is_invalidated_when_payout_changes() {
    // Finding #8: changing a payout between preview and apply must return 409 Conflict.
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('s1', 'honeygain', 'server', '', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('s2', 'honeygain', 'worker-1', '00000000-0000-4000-8000-000000000001', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
             VALUES ('honeygain', 19.75, 'USD', '2026-12-01', 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
             VALUES ('honeygain', 0.0, 'USD', '2026-12-02', 'server', '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
             VALUES ('honeygain', 5.0, 'USD', '2026-12-01', 'worker-1', '00000000-0000-4000-8000-000000000001')",
            [],
        )
        .unwrap();
    });

    let secret = Secret::new("preview-stale-payout-secret");
    let app = routes(store.clone(), &secret).layer(Extension(owner(1)));
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/earnings/accounts/preview")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids": ["s1", "s2"], "scope": "history"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let preview: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    let token = preview["token"].as_str().unwrap().to_owned();

    // Mutate payouts before applying the preview token.
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at) \
             VALUES ('honeygain', 20.0, 'USD', 1, 'paypal', '2026-12-02 10:00:00')",
            [],
        )
        .unwrap();
    });

    let resp = app
        .oneshot(
            Request::post("/api/earnings/accounts/apply")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids": ["s1", "s2"], "scope": "history", "approve": true, "token": token})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn preview_allocates_once_for_native_and_usd_together() {
    // Finding #9: unpriced EUR stream drops 19.75 -> 0 (deeper) while priced EUR stream (rate 2)
    // drops 19.00 -> 0. One 20 EUR payout must go to the unpriced deeper drop for BOTH native and USD,
    // yielding 0.25 EUR native and 0.00 USD (never 2.00 USD).
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('s_unpriced', 'honeygain', 'server', '00000000-0000-4000-8000-000000000001', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired) \
             VALUES ('s_priced', 'honeygain', 'worker-1', '00000000-0000-4000-8000-000000000002', 0)",
            [],
        )
        .unwrap();
        for (date, bal, rate, src, acct) in [
            ("2026-12-01", 19.75, None, "server", "00000000-0000-4000-8000-000000000001"),
            ("2026-12-02", 0.0, None, "server", "00000000-0000-4000-8000-000000000001"),
            ("2026-12-01", 19.0, Some(2.0), "worker-1", "00000000-0000-4000-8000-000000000002"),
            ("2026-12-02", 0.0, Some(2.0), "worker-1", "00000000-0000-4000-8000-000000000002"),
        ] {
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, fx_rate_usd, date, source, account_id) \
                 VALUES ('honeygain', ?1, 'EUR', ?2, ?3, ?4, ?5)",
                rusqlite::params![bal, rate, date, src, acct],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at) \
             VALUES ('honeygain', 20.0, 'EUR', 1, 'paypal', '2026-12-02 10:00:00')",
            [],
        )
        .unwrap();
    });

    let secret = Secret::new("preview-single-alloc-secret");
    let app = routes(store.clone(), &secret).layer(Extension(owner(1)));
    let resp = app
        .oneshot(
            Request::post("/api/earnings/accounts/preview")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"ids": ["s_unpriced", "s_priced"], "scope": "history"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 64 * 1024).await.unwrap()).unwrap();
    assert!(
        (body["before"]["accrued_native"]["EUR"]
            .as_f64()
            .unwrap_or(-1.0)
            - 0.25)
            .abs()
            < 1e-6,
        "native EUR must be 0.25: {body}"
    );
    assert!(
        body["before"]["accrued_usd"].as_f64().unwrap_or(-1.0).abs() < 1e-6,
        "USD must be 0.00 (payout allocated to unpriced drop, not reallocated to priced drop): {body}"
    );
}
