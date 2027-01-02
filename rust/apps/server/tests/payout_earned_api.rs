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

async fn get_body(app: &axum::Router, path: &str) -> axum::body::Bytes {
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
    to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap()
}

async fn get_json(app: &axum::Router, path: &str) -> Value {
    serde_json::from_slice(&get_body(app, path).await).unwrap()
}

async fn get_text(app: &axum::Router, path: &str) -> String {
    String::from_utf8(get_body(app, path).await.to_vec()).unwrap()
}

fn test_routers(
    store: Arc<ServerStore>,
    fixed_now: chrono::DateTime<Utc>,
) -> cashpilot_server::router::ServerRouters {
    build_routers(ServerRouterConfig {
        store,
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
    .unwrap()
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
    let app = test_routers(store.clone(), fixed_now).ui;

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

#[tokio::test]
async fn fleet_economics_allocates_payouts_over_full_history_before_windowing() {
    // Finding #1: Account A opens BEFORE the 30-day cutoff (2026-11-25: 19.75 -> 2026-12-10: 0.00)
    // and Account B drops inside the window (2026-12-09: 16.00 -> 2026-12-10: 0.00, drop 16 >= 0.75 * 20).
    // One confirmed 20.00 payout on 2026-12-10 belongs to Account A's deeper -19.75 drop
    // (which crosses the cutoff and is excluded from the 30-day window). Truncating SQL before
    // allocating or double-crediting leaks the 20.00 payout to Account B and falsely reports 4.00 earned.
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password("PayoutEconOwner123!").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workers (id, name, url, client_id, status, key_confirmed, containers, registered_at) \
             VALUES (1, 'box-1', 'http://10.0.0.5:8081', 'box-1', 'online', 1, \
                     '[{\"name\":\"cashpilot-honeygain\",\"slug\":\"honeygain\",\"status\":\"running\"}]', \
                     '2026-11-01 00:00:00')",
            [],
        )
        .unwrap();
        for (date, bal, src, acct) in [
            ("2026-11-25", 19.75, "server", "00000000-0000-4000-8000-000000000001"),
            ("2026-12-10", 0.00, "server", "00000000-0000-4000-8000-000000000001"),
            ("2026-12-09", 16.00, "worker-1", "00000000-0000-4000-8000-000000000002"),
            ("2026-12-10", 0.00, "worker-1", "00000000-0000-4000-8000-000000000002"),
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
             VALUES ('honeygain', 20.00, 'USD', 1, 'paypal', '2026-12-10 12:00:00')",
            [],
        )
        .unwrap();
    });

    let fixed_now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let routers = test_routers(store.clone(), fixed_now);

    let econ = get_json(&routers.ui, "/api/fleet/economics").await;
    // Account B earned 0.00 inside the 30-day window (not 4.00 from Account A's payout).
    let earned_hg = econ["monthly_gross"].as_f64().unwrap_or(-1.0);
    assert!(
        earned_hg.abs() < 1e-6,
        "fleet economics must not leak pre-window Account A payout onto Account B: {econ}"
    );
}

#[tokio::test]
async fn pending_future_account_link_respects_tomorrow_in_summary_breakdown_and_payout_progress() {
    // Review Finding 1 (Major): two honeygain accounts with 10.00 and 12.00 USD on 2027-01-01
    // linked with scope `future` (effective 2027-01-02) must still show 22.00 (and change 2.00)
    // on 2027-01-01 in summary, breakdown, and payout-progress, and switch to 10.00 on 2027-01-02
    // even when the cache was populated on 2027-01-01.
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password("FutureLinkOwner123!").unwrap();
    let acc_a = "00000000-0000-4000-8000-000000000001";
    let acc_b = "00000000-0000-4000-8000-000000000002";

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
        for (date, bal, src, acct) in [
            ("2026-12-31", 10.0, "server", acc_a),
            ("2026-12-31", 10.0, "desktop", acc_b),
            ("2027-01-01", 10.0, "server", acc_a),
            ("2027-01-01", 12.0, "desktop", acc_b),
        ] {
            conn.execute(
                "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
                 VALUES ('honeygain', ?1, 'USD', ?2, ?3, ?4)",
                rusqlite::params![bal, date, src, acct],
            )
            .unwrap();
        }
        let stream_a: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND source='server' AND account_id=?1",
                [acc_a],
                |r| r.get(0),
            )
            .unwrap();
        let stream_b: String = conn
            .query_row(
                "SELECT id FROM source_accounts WHERE platform='honeygain' AND source='desktop' AND account_id=?1",
                [acc_b],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO account_rules (stream, effective, canonical) \
             VALUES (?1, '2027-01-02', ?1), (?2, '2027-01-02', ?1)",
            rusqlite::params![&stream_a, &stream_b],
        )
        .unwrap();
    });

    // Today: 2027-01-01 (before the future link takes effect).
    let day1 = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
    let app_day1 = test_routers(store.clone(), day1).ui;

    let summary1 = get_json(&app_day1, "/api/earnings/summary").await;
    assert_eq!(summary1["total"], json!(22.0), "summary1={summary1}");

    let breakdown1 = get_json(&app_day1, "/api/earnings/breakdown").await;
    let hg1 = breakdown1
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["platform"] == "honeygain")
        .expect("honeygain in breakdown");
    assert_eq!(hg1["balance"], json!(22.0), "hg1={hg1}");
    assert_eq!(hg1["delta"], json!(2.0), "hg1={hg1}");

    let progress1 = get_json(&app_day1, "/api/services/honeygain/payout-progress").await;
    assert_eq!(
        progress1["current_balance"],
        json!(22.0),
        "progress1={progress1}"
    );

    // Tomorrow: 2027-01-02 (same DB, cache already populated on 2027-01-01).
    let day2 = Utc.with_ymd_and_hms(2027, 1, 2, 12, 0, 0).unwrap();
    let app_day2 = test_routers(store.clone(), day2).ui;

    let summary2 = get_json(&app_day2, "/api/earnings/summary").await;
    assert_eq!(summary2["total"], json!(10.0), "summary2={summary2}");

    let progress2 = get_json(&app_day2, "/api/services/honeygain/payout-progress").await;
    assert_eq!(
        progress2["current_balance"],
        json!(10.0),
        "progress2={progress2}"
    );
}

#[tokio::test]
#[ignore = "3-year 30x3 performance benchmark; run with --ignored --nocapture"]
async fn bench_three_years_30_services_3_accounts() {
    use std::time::Instant;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password("BenchOwner123!").unwrap();

    let services: Vec<String> = (0..30).map(|i| format!("svc-{i:02}")).collect();
    let accounts = [
        ("server", "00000000-0000-4000-8000-000000000001"),
        ("worker-1", "00000000-0000-4000-8000-000000000002"),
        ("worker-2", "00000000-0000-4000-8000-000000000003"),
    ];
    let containers_json: Value = Value::Array(
        services
            .iter()
            .map(|s| json!({"name": format!("cashpilot-{s}"), "slug": s, "status": "running"}))
            .collect(),
    );
    let apps_json: Value = Value::Array(
        services
            .iter()
            .map(|s| json!({"slug": s, "status": "running"}))
            .collect(),
    );

    let seed_start = Instant::now();
    store.with_connection_mut(|conn| {
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO workers (id, name, url, client_id, status, key_confirmed, containers, registered_at) \
             VALUES (1, 'box-1', 'http://10.0.0.5:8081', 'box-1', 'online', 1, ?1, '2024-01-01 00:00:00')",
            rusqlite::params![containers_json.to_string()],
        )
        .unwrap();
        let mut e_stmt = tx
            .prepare(
                "INSERT INTO earnings (platform, balance, currency, date, source, account_id) \
                 VALUES (?1, ?2, 'USD', ?3, ?4, ?5)",
            )
            .unwrap();
        let mut p_stmt = tx
            .prepare(
                "INSERT INTO payouts (platform, amount, currency, confirmed, method, detected_at) \
                 VALUES (?1, 20.0, 'USD', 1, 'paypal', ?2)",
            )
            .unwrap();
        let start = chrono::NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
        let dates: Vec<String> = (0..1095)
            .map(|d| (start + chrono::Duration::days(d)).format("%Y-%m-%d").to_string())
            .collect();
        for svc in &services {
            for (src, acct) in accounts {
                let mut bal = 0.0_f64;
                for (idx, date_str) in dates.iter().enumerate() {
                    bal += 0.25;
                    if idx > 0 && idx % 80 == 0 {
                        bal = (bal - 20.0).max(0.0);
                        p_stmt
                            .execute(rusqlite::params![svc, format!("{date_str} 12:00:00")])
                            .unwrap();
                    }
                    e_stmt
                        .execute(rusqlite::params![svc, bal, date_str, src, acct])
                        .unwrap();
                }
            }
        }
        drop(e_stmt);
        drop(p_stmt);
        tx.commit().unwrap();
    });
    eprintln!(
        "server 3y 30x3 seed (98,550 daily rows) took {:?}",
        seed_start.elapsed()
    );

    let fixed_now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let app = test_routers(store.clone(), fixed_now).ui;

    for run in 1..=2 {
        let t = Instant::now();
        let sum = get_json(&app, "/api/earnings/summary").await;
        assert!(sum["month"].as_f64().is_some());
        eprintln!("server /api/earnings/summary run {run}: {:?}", t.elapsed());

        let t = Instant::now();
        let hb_resp = app
            .clone()
            .oneshot(
                Request::post("/api/workers/heartbeat")
                    .header(header::AUTHORIZATION, format!("Bearer {FLEET_KEY}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        json!({
                            "name": "Pixel-Bench",
                            "client_id": "android-bench-1",
                            "apps": apps_json,
                            "system_info": {"os": "android", "device_type": "phone"}
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(hb_resp.status(), StatusCode::OK);
        eprintln!(
            "server POST /api/workers/heartbeat run {run}: {:?}",
            t.elapsed()
        );

        let t = Instant::now();
        let econ = get_json(&app, "/api/fleet/economics").await;
        assert!(econ.is_object());
        eprintln!("server /api/fleet/economics run {run}: {:?}", t.elapsed());
    }
}

async fn send_admin_json(
    app: &axum::Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"));
    let payload = match body {
        Some(v) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(req.body(payload).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, json)
}

#[tokio::test]
async fn custom_service_created_via_api_accepts_manual_payout_and_counts_in_totals() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let hash = hash_password("CustomPayoutOwner123!").unwrap();
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (username, password, role) VALUES ('owner', ?1, 'owner')",
            rusqlite::params![hash],
        )
        .unwrap();
    });

    let fixed_now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let app = test_routers(store.clone(), fixed_now).ui;

    let (st, created) = send_admin_json(
        &app,
        "POST",
        "/api/custom-services",
        Some(json!({
            "name": "My Box",
            "image": "alpine:3.20"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "create custom service: {created}");
    let slug = created["slug"].as_str().unwrap().to_owned();
    assert_eq!(slug, "custom-my-box");

    let (st, usd_out) = send_admin_json(
        &app,
        "POST",
        "/api/earnings/payouts",
        Some(json!({
            "platform": slug,
            "amount": 25.0,
            "currency": "USD",
            "method": "PayPal",
            "date": "2026-12-20"
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "USD payout on custom service: {usd_out}"
    );
    assert_eq!(usd_out["ok"], true);
    assert_eq!(usd_out["currency"], "USD");
    assert_eq!(usd_out["priced"], true);
    let usd_id = usd_out["id"].as_i64().unwrap();

    let progress_usd = get_json(&app, &format!("/api/services/{slug}/payout-progress")).await;
    assert_eq!(
        progress_usd["confirmed_payout_count"], 1,
        "progress_usd={progress_usd}"
    );
    assert_eq!(
        progress_usd["lifetime_earned"],
        json!(25.0),
        "progress_usd={progress_usd}"
    );
    assert_eq!(
        progress_usd["record_currency"], "USD",
        "progress_usd={progress_usd}"
    );

    let (st, eur_out) = send_admin_json(
        &app,
        "POST",
        "/api/earnings/payouts",
        Some(json!({
            "platform": slug,
            "amount": 10.0,
            "currency": "EUR",
            "method": "SEPA",
            "date": "2026-12-15"
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "EUR payout on custom service: {eur_out}"
    );
    assert_eq!(eur_out["ok"], true);
    assert_eq!(eur_out["currency"], "EUR");
    assert_eq!(eur_out["priced"], false);
    let eur_id = eur_out["id"].as_i64().unwrap();

    let progress = get_json(&app, &format!("/api/services/{slug}/payout-progress")).await;
    assert_eq!(progress["confirmed_payout_count"], 2, "progress={progress}");
    assert!(
        progress["lifetime_earned"].is_null(),
        "25 USD plus unpriced 10 EUR must yield null lifetime_earned: {progress}"
    );
    assert_eq!(progress["record_currency"], "USD", "progress={progress}");

    let summary = get_json(&app, "/api/earnings/summary").await;
    assert_eq!(summary["paid_out"], json!(25.0), "summary={summary}");
    assert_eq!(summary["earned_all_time"], json!(25.0), "summary={summary}");
    assert_eq!(summary["unpriced_payouts"], json!(1), "summary={summary}");

    let (st, deleted) = send_admin_json(
        &app,
        "DELETE",
        &format!("/api/custom-services/{slug}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "delete custom service: {deleted}");

    let (st, _) = send_admin_json(
        &app,
        "POST",
        "/api/earnings/payouts",
        Some(json!({
            "platform": slug,
            "amount": 5.0,
            "currency": "USD"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _) = send_admin_json(
        &app,
        "GET",
        &format!("/api/services/{slug}/payout-progress"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let listed = get_json(&app, &format!("/api/earnings/payouts?platform={slug}")).await;
    assert_eq!(listed["confirmed"].as_array().unwrap().len(), 2);

    for id in [usd_id, eur_id] {
        let (st, res) =
            send_admin_json(&app, "DELETE", &format!("/api/earnings/payouts/{id}"), None).await;
        assert_eq!(st, StatusCode::OK, "delete payout {id}: {res}");
    }
    let after = get_json(&app, &format!("/api/earnings/payouts?platform={slug}")).await;
    assert!(after["confirmed"].as_array().unwrap().is_empty());
}
