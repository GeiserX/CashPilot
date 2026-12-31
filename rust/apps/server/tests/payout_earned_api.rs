use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy, hash_password};
use cashpilot_store_server::{OpenOptions, ServerStore};
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN_KEY: &str = "payout-earned-admin-key-123456";
const FLEET_KEY: &str = "payout-earned-fleet-key-123456";

async fn get_json(app: &axum::Router, path: &str) -> Value {
    let resp = app
        .clone()
        .oneshot(
            Request::get(path)
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "GET {path} failed");
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn get_text(app: &axum::Router, path: &str) -> String {
    let resp = app
        .clone()
        .oneshot(
            Request::get(path)
                .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "GET {path} failed");
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn server_routes_recover_earnings_around_confirmed_payouts() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password("PayoutTestOwner123!").unwrap();

    // Freeze at 2026-12-31T12:00:00Z.
    // Honeygain readings:
    // - 2026-11-30: 10.00 (baseline before December)
    // - 2026-12-01: 10.50 (+0.50)
    // - 2026-12-10: 19.75 (+9.25)
    // - 2026-12-11:  0.00 (+0.25 with confirmed 20.00 USD payout on 2026-12-11)
    // - 2026-12-31:  5.00 (+5.00)
    // Total December earned: 0.50 + 9.25 + 0.25 + 5.00 = 15.00 (vs 14.75 without fix).
    // Daily rate over [2026-12-01..=2026-12-31] (30 elapsed days):
    //   gains after 2026-12-01 = 9.25 + 0.25 + 5.00 = 14.50 -> 14.50 / 30 = 0.483333.../day.
    //   remaining to $20 minimum = 15.00 -> days_to_minimum = ceil(15.0 / (14.5/30)) = 32 (or round).
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO deployments (slug, container_id, status) VALUES ('honeygain', 'cid-hg', 'running')",
            [],
        )
        .unwrap();
        for (date, balance) in [
            ("2026-11-30", 10.00),
            ("2026-12-01", 10.50),
            ("2026-12-10", 19.75),
            ("2026-12-11", 0.00),
            ("2026-12-31", 5.00),
        ] {
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
                 VALUES ('honeygain', ?1, 'USD', ?2, 'server', '')",
                rusqlite::params![balance, date],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at, confirmed_at) \
             VALUES ('honeygain', 20.00, 'USD', 1, 'paypal', '2026-12-11 10:00:00', '2026-12-11 10:05:00')",
            [],
        )
        .unwrap();
        // Also an unconfirmed payout that must NOT be counted.
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at) \
             VALUES ('honeygain', 50.00, 'USD', 0, 'paypal', '2026-12-11 11:00:00')",
            [],
        )
        .unwrap();
    });

    let fixed_now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let routers = build_routers(ServerRouterConfig {
        store: store.clone(),
        secret_key: Secret::new("payout-earned-test-secret-0123456789"),
        bearer: BearerKeys {
            readonly: None,
            admin: Some(Secret::new(ADMIN_KEY)),
            fleet: Some(Secret::new(FLEET_KEY)),
            metrics: None,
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
        fixed_now: Some(fixed_now),
    })
    .unwrap();
    let app = routers.ui;

    // 1. /api/earnings/summary: month recovers the 0.25 on payout day (15.00, not 14.75).
    let summary = get_json(&app, "/api/earnings/summary").await;
    assert_eq!(summary["month"], json!(15.0), "summary={summary}");
    assert_eq!(summary["earned_all_time"], json!(25.0), "summary={summary}");

    // 2. /api/earnings/daily: Dec 11 bar shows 0.25 instead of 0.0.
    let daily = get_json(&app, "/api/earnings/daily?days=30").await;
    let dec11 = daily
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["date"] == "Dec 11")
        .expect("Dec 11 in daily chart");
    assert_eq!(dec11["amount"], json!(0.25), "daily dec11={dec11}");

    // 3. /api/services/honeygain/payout-progress: rate_per_day uses the payout-aware gain.
    let progress = get_json(&app, "/api/services/honeygain/payout-progress").await;
    let rate = progress["projection"]["rate_per_day"]
        .as_f64()
        .expect("projection.rate_per_day must be present");
    let expected_rate = 14.50 / 30.0;
    assert!(
        (rate - expected_rate).abs() < 1e-2,
        "rate_per_day={rate}, expected ~{expected_rate:.4}, progress={progress}"
    );

    // 4. /api/earnings/income.csv: includes the 2026-12-11 0.25 USD earning row.
    let csv = get_text(
        &app,
        "/api/earnings/income.csv?start=2026-12-01&end=2026-12-31&format=cashpilot",
    )
    .await;
    assert!(
        csv.lines()
            .any(|line| line.starts_with("2026-12-11,")
                && line.contains(",earned,honeygain,USD,0.25")),
        "income.csv missing 2026-12-11 0.25 earned row:\n{csv}"
    );

    // 5. /api/earnings/net?days=30: spans with open_day >= 2026-12-01 total 14.50 (not 14.25).
    let net = get_json(&app, "/api/earnings/net?days=30").await;
    assert_eq!(net["total_gross"], json!(14.5), "net={net}");
}
