//! Integration tests for per-node settlement totals (`node_earnings`, 3.x issue #488)
//! across `/api/earnings/summary` and `/api/services/{slug}/payout-progress`.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings, secrets::Secret};
use cashpilot_server::router::{ServerRouterConfig, build_routers_with_live_state};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{LiveRates, ServerJobs};
use cashpilot_store_server::{OpenOptions, ServerStore, ops::node_totals_from_conn};
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

fn build_app(dir: &std::path::Path, myst_usd: Option<f64>) -> (Arc<ServerStore>, Router, String) {
    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir, OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        EndpointOverrides::new(),
    );
    let mut crypto_usd = std::collections::BTreeMap::new();
    if let Some(rate) = myst_usd {
        crypto_usd.insert("MYST".to_owned(), rate);
    }
    let rates = LiveRates::from_rates(cashpilot_pricing::Rates {
        fiat: Default::default(),
        crypto_usd,
    });
    let fixed_now = Utc.with_ymd_and_hms(2026, 6, 25, 12, 0, 0).unwrap();
    let token = "owner-fixture-token-1234567890";
    let routers = build_routers_with_live_state(
        ServerRouterConfig {
            store: store.clone(),
            secret_key: Secret::new("signing-key-fixture-0123456789abcdef0123456789abcdef"),
            bearer: BearerKeys {
                admin: Some(Secret::new(token)),
                readonly: Some(Secret::new("readonly-fixture-token-1234567890")),
                fleet: Some(Secret::new("fleet-fixture-token-123456")),
                metrics: None,
            },
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            session_epoch: 0.0,
            metrics_enabled: true,
            fleet_tls_enabled: false,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            rates: Some(rates),
            fixed_now: Some(fixed_now),
        },
        false,
        Some(jobs.fleet.clone()),
        Some(jobs.network_stats.clone()),
    )
    .unwrap();
    (store, routers.ui, token.to_owned())
}

async fn get_json(app: Router, uri: &str, token: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

fn seed_mysterium_balance(store: &ServerStore, balance: f64, fx_rate_usd: Option<f64>) {
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO source_accounts (id, platform, source, account_id, retired)
             VALUES ('myst-0', 'mysterium', 'server', '', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
             VALUES ('mysterium', ?1, 'MYST', '2026-06-20', ?2, 'server', '')",
            rusqlite::params![balance, fx_rate_usd],
        )
        .unwrap();
    });
}

#[tokio::test]
async fn node_totals_no_history_flags_unpriced_and_keeps_lifetime() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app, token) = build_app(dir.path(), Some(0.1));
    seed_mysterium_balance(&store, 1.0, Some(0.1));
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency)
             VALUES ('mysterium', 'a', 1.0, 101.0, 0.0, 'MYST')",
            [],
        )
        .unwrap();
        let nt = node_totals_from_conn(conn).unwrap();
        assert_eq!(nt["mysterium"].settled_gross, 100.0);
        assert_eq!(nt["mysterium"].settled, None);
        assert_eq!(nt["mysterium"].lifetime, 101.0);
    });

    let (st, summary) = get_json(app.clone(), "/api/earnings/summary", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], json!(0.1));
    assert_eq!(summary["paid_out"], json!(0.0));
    assert_eq!(summary["earned_all_time"], json!(0.1));
    assert_eq!(summary["unpriced_payouts"], json!(1));

    let (st, prog) = get_json(app, "/api/services/mysterium/payout-progress", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["lifetime_earned"], json!(101.0));
}

#[tokio::test]
async fn node_totals_history_with_fee_adds_net_settled_to_paid_out() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app, token) = build_app(dir.path(), Some(0.1));
    seed_mysterium_balance(&store, 1.0, Some(0.1));
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO node_earnings
             (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees)
             VALUES ('mysterium', 'a', 1.0, 101.0, 0.0, 'MYST', 80.0, 20.0)",
            [],
        )
        .unwrap();
    });

    let (st, summary) = get_json(app.clone(), "/api/earnings/summary", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], json!(0.1));
    assert_eq!(summary["paid_out"], json!(8.0));
    assert_eq!(summary["earned_all_time"], json!(8.1));
    assert_eq!(summary["unpriced_payouts"], json!(0));

    let (st, prog) = get_json(app, "/api/services/mysterium/payout-progress", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["lifetime_earned"], json!(101.0));
}

#[tokio::test]
async fn node_totals_two_nodes_with_different_fees_weight_by_history() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app, token) = build_app(dir.path(), Some(0.1));
    seed_mysterium_balance(&store, 3.0, Some(0.1));
    store.with_connection(|conn| {
        // 100 gross each (200 total). Fee share = (60 + 25) / (240 + 60 + 75 + 25) = 85 / 400 = 0.2125.
        // Net settled = 200 * (1 - 0.2125) = 157.5 MYST -> $15.75 USD at $0.10/MYST.
        conn.execute(
            "INSERT INTO node_earnings
             (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees)
             VALUES ('mysterium', 'a', 1.0, 101.0, 0.0, 'MYST', 240.0, 60.0),
                    ('mysterium', 'b', 2.0, 102.0, 0.0, 'MYST', 75.0, 25.0)",
            [],
        )
        .unwrap();
        let nt = node_totals_from_conn(conn).unwrap();
        assert_eq!(nt["mysterium"].settled_gross, 200.0);
        assert_eq!(nt["mysterium"].settled, Some(157.5));
        assert_eq!(nt["mysterium"].lifetime, 203.0);
    });

    let (st, summary) = get_json(app.clone(), "/api/earnings/summary", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["paid_out"], json!(15.75));
    assert_eq!(summary["earned_all_time"], json!(16.05));
    assert_eq!(summary["unpriced_payouts"], json!(0));

    let (st, prog) = get_json(app, "/api/services/mysterium/payout-progress", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["lifetime_earned"], json!(203.0));
}

#[tokio::test]
async fn node_totals_zero_settled_and_balance_above_lifetime_add_nothing() {
    for (balance, lifetime) in [(10.0, 10.0), (15.0, 10.0)] {
        let dir = tempfile::tempdir().unwrap();
        let (store, app, token) = build_app(dir.path(), Some(0.1));
        seed_mysterium_balance(&store, balance, Some(0.1));
        store.with_connection(|conn| {
            conn.execute(
                "INSERT INTO node_earnings (platform, node, balance, lifetime, baseline, currency)
                 VALUES ('mysterium', 'a', ?1, ?2, 0.0, 'MYST')",
                rusqlite::params![balance, lifetime],
            )
            .unwrap();
            let nt = node_totals_from_conn(conn).unwrap();
            assert_eq!(nt["mysterium"].settled_gross, 0.0);
        });

        let (st, summary) = get_json(app, "/api/earnings/summary", &token).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(summary["paid_out"], json!(0.0));
        assert_eq!(summary["unpriced_payouts"], json!(0));
    }
}

#[tokio::test]
async fn node_totals_unknown_live_rate_flags_unpriced() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app, token) = build_app(dir.path(), None);
    seed_mysterium_balance(&store, 1.0, Some(0.1));
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO node_earnings
             (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees)
             VALUES ('mysterium', 'a', 1.0, 101.0, 0.0, 'MYST', 80.0, 20.0)",
            [],
        )
        .unwrap();
    });

    let (st, summary) = get_json(app.clone(), "/api/earnings/summary", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["paid_out"], json!(0.0));
    assert_eq!(summary["unpriced_payouts"], json!(1));

    let (st, prog) = get_json(app, "/api/services/mysterium/payout-progress", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["lifetime_earned"], json!(101.0));
}

#[tokio::test]
async fn node_totals_excludes_old_confirmed_payout_so_nothing_counts_twice() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app, token) = build_app(dir.path(), Some(0.1));
    seed_mysterium_balance(&store, 1.0, Some(0.1));
    store.with_connection(|conn| {
        // Old confirmed payout (priced) and an old unpriced confirmed payout for mysterium.
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
             VALUES ('mysterium', 50.0, 'MYST', 0.1, 1, '', '2026-06-01 10:00:00'),
                    ('mysterium', 10.0, 'MYST', NULL, 1, '', '2026-06-02 10:00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO node_earnings
             (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees)
             VALUES ('mysterium', 'a', 1.0, 101.0, 0.0, 'MYST', 80.0, 20.0)",
            [],
        )
        .unwrap();
    });

    let (st, summary) = get_json(app, "/api/earnings/summary", &token).await;
    assert_eq!(st, StatusCode::OK);
    // Only the node settlement (100 * 0.8 * 0.1 = 8.0) counts; old payouts and old unpriced are excluded.
    assert_eq!(summary["paid_out"], json!(8.0));
    assert_eq!(summary["unpriced_payouts"], json!(0));
}

#[tokio::test]
async fn node_totals_failed_read_falls_back_to_balance_plus_confirmed_payouts() {
    let dir = tempfile::tempdir().unwrap();
    let (store, app, token) = build_app(dir.path(), Some(0.1));
    seed_mysterium_balance(&store, 10.0, Some(0.1));
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at)
             VALUES ('mysterium', 50.0, 'MYST', 0.1, 1, '', '2026-06-10 10:00:00')",
            [],
        )
        .unwrap();
        conn.execute("DROP TABLE node_earnings", []).unwrap();
    });

    let (st, summary) = get_json(app.clone(), "/api/earnings/summary", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["total"], json!(1.0));
    assert_eq!(summary["paid_out"], json!(5.0));
    assert_eq!(summary["earned_all_time"], json!(6.0));
    assert_eq!(summary["unpriced_payouts"], json!(0));

    let (st, prog) = get_json(app, "/api/services/mysterium/payout-progress", &token).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prog["lifetime_earned"], json!(60.0));
}

#[tokio::test]
async fn node_totals_multi_currency_keeps_last_currency_row_matching_3x() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _app, _token) = build_app(dir.path(), Some(0.1));
    store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO node_earnings
             (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees)
             VALUES ('mysterium', 'a', 1.0, 11.0, 0.0, 'EUR', 8.0, 2.0),
                    ('mysterium', 'b', 2.0, 22.0, 0.0, 'MYST', 16.0, 4.0)",
            [],
        )
        .unwrap();
        let nt = node_totals_from_conn(conn).unwrap();
        assert_eq!(nt["mysterium"].currency, "MYST");
        assert_eq!(nt["mysterium"].lifetime, 22.0);
        assert_eq!(nt["mysterium"].settled_gross, 20.0);
        assert_eq!(nt["mysterium"].settled, Some(16.0));
    });
}
