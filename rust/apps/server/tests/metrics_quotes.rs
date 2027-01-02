//! End-to-end tests proving `/metrics` values non-USD balances from live
//! CoinGecko + Frankfurter quotes refreshed by `Job::ExchangeRates`, and falls
//! back to stored `priced_usd` exactly when 3.x would have no quote.
use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    http::{Request, StatusCode},
    routing::get,
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::{NewEarning, OpenOptions, ServerStore};
use serde_json::json;
use tokio::net::TcpListener;
use tower::ServiceExt;

/// Guard global `cashpilot_metrics_api::live` registry across tests in this binary.
async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    SERIAL.lock().await
}

async fn spawn_mock(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

fn build_metrics_app(store: Arc<ServerStore>, rates: LiveRates) -> Router {
    build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new(["metrics", "-", "quotes", "-", "fixture"].concat()),
        bearer: BearerKeys::default(),
        session_epoch: 1.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: true,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: Some(rates),
        fixed_now: None,
    })
    .unwrap()
    .ui
}

async fn scrape_metrics(app: &Router) -> String {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn metric_line<'a>(body: &'a str, prefix: &str) -> Option<&'a str> {
    body.lines().find(|line| line.starts_with(prefix))
}

#[tokio::test]
async fn metrics_uses_live_quotes_and_falls_back_to_priced_usd_like_3x() {
    let _guard = serial().await;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();

    // 1. MYST: balance 20, stored fx_rate_usd 0.05 (stored priced_usd = 1.0).
    // 2. EUR: balance 80, stored fx_rate_usd 1.0 (stored priced_usd = 80.0).
    // 3. BTC: balance 2, stored fx_rate_usd 50000.0 (stored priced_usd = 100000.0).
    // 4. XMR: balance 5, no stored fx_rate_usd (stored priced_usd = NULL).
    // 5. GRASS: balance 1000, UNPRICED_BY_DESIGN (must never count in USD even with fx_rate_usd).
    for (platform, balance, currency, fx_rate_usd) in [
        ("mysterium", 20.0, "MYST", Some(0.05)),
        ("fiat-plat", 80.0, "EUR", Some(1.0)),
        ("ocean", 2.0, "BTC", Some(50000.0)),
        ("supportxmr", 5.0, "XMR", None),
        ("grass", 1000.0, "GRASS", Some(0.99)),
    ] {
        store
            .save_earning(&NewEarning {
                platform,
                balance,
                currency,
                date: &today,
                fx_rate_usd,
                source: "server",
                earned: None,
                payout_address: None,
                account_id: None,
                collector: false,
                account: None,
            })
            .unwrap();
    }

    let store = Arc::new(store);

    // Phase A: before quotes load (empty LiveRates), /metrics falls back to stored priced_usd
    // and omits XMR (no quote, no priced_usd) and GRASS (UNPRICED_BY_DESIGN).
    let rates = LiveRates::new();
    let app_before = build_metrics_app(Arc::clone(&store), rates.clone());
    let text_before = scrape_metrics(&app_before).await;

    assert_eq!(
        metric_line(
            &text_before,
            "cashpilot_earnings_balance_usd{platform=\"mysterium\"}"
        ),
        Some("cashpilot_earnings_balance_usd{platform=\"mysterium\"} 1.0")
    );
    assert_eq!(
        metric_line(
            &text_before,
            "cashpilot_earnings_balance_usd{platform=\"fiat-plat\"}"
        ),
        Some("cashpilot_earnings_balance_usd{platform=\"fiat-plat\"} 80.0")
    );
    assert_eq!(
        metric_line(
            &text_before,
            "cashpilot_earnings_balance_usd{platform=\"ocean\"}"
        ),
        Some("cashpilot_earnings_balance_usd{platform=\"ocean\"} 100000.0")
    );
    assert_eq!(
        metric_line(
            &text_before,
            "cashpilot_earnings_balance_usd{platform=\"supportxmr\"}"
        ),
        None,
        "missing quote + NULL priced_usd must be omitted"
    );
    assert_eq!(
        metric_line(
            &text_before,
            "cashpilot_earnings_balance_usd{platform=\"grass\"}"
        ),
        None,
        "UNPRICED_BY_DESIGN (GRASS) must never count in USD"
    );
    assert_eq!(
        metric_line(&text_before, "cashpilot_earnings_total_usd "),
        Some("cashpilot_earnings_total_usd 100081.0")
    );

    // Phase B: refresh LiveRates from local mock CoinGecko (MYST=0.25, BTC omitted)
    // and Frankfurter (EUR=0.80 -> 80 EUR = 100 USD).
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mock = spawn_mock(
        Router::new()
            .route(
                "/api/v3/simple/price",
                get(|| async { Json(json!({ "mysterium": { "usd": 0.25 } })) }),
            )
            .route(
                "/v2/rates",
                get(move || {
                    let day = today.clone();
                    async move {
                        Json(json!([
                            {"date": day, "base": "USD", "quote": "EUR", "rate": 0.80}
                        ]))
                    }
                }),
            ),
    )
    .await;
    rates
        .refresh(
            &HttpClient::default(),
            &EndpointOverrides::new()
                .with_base("exchange_rates", &mock)
                .with_base("exchange_rates_fiat", &mock),
        )
        .await;

    // Fresh router (new 30 s metrics cache) sharing the now-populated LiveRates.
    let app_after = build_metrics_app(Arc::clone(&store), rates.clone());
    let text_after = scrape_metrics(&app_after).await;

    assert_eq!(
        metric_line(
            &text_after,
            "cashpilot_earnings_balance_usd{platform=\"mysterium\"}"
        ),
        Some("cashpilot_earnings_balance_usd{platform=\"mysterium\"} 5.0"),
        "MYST must be valued at live CoinGecko quote (20 * 0.25 = 5.0), not stored 1.0"
    );
    assert_eq!(
        metric_line(
            &text_after,
            "cashpilot_earnings_balance_usd{platform=\"fiat-plat\"}"
        ),
        Some("cashpilot_earnings_balance_usd{platform=\"fiat-plat\"} 100.0"),
        "EUR must be valued at live Frankfurter quote (80 / 0.80 = 100.0), not stored 80.0"
    );
    assert_eq!(
        metric_line(
            &text_after,
            "cashpilot_earnings_balance_usd{platform=\"ocean\"}"
        ),
        Some("cashpilot_earnings_balance_usd{platform=\"ocean\"} 100000.0"),
        "BTC omitted by CoinGecko must fall back to stored priced_usd"
    );
    assert_eq!(
        metric_line(
            &text_after,
            "cashpilot_earnings_balance_usd{platform=\"supportxmr\"}"
        ),
        None
    );
    assert_eq!(
        metric_line(
            &text_after,
            "cashpilot_earnings_balance_usd{platform=\"grass\"}"
        ),
        None
    );
    assert_eq!(
        metric_line(&text_after, "cashpilot_earnings_total_usd "),
        Some("cashpilot_earnings_total_usd 100105.0")
    );
}

/// 3.x stores any quote `float()` accepts, so a CoinGecko `"usd": "nan"` lands in
/// the live cache as NaN. JSON has no NaN, and one `null` in the snapshot's quote map
/// must not blank every other conversion: EUR still values at its live rate.
#[tokio::test]
async fn metrics_keeps_finite_quotes_when_the_cache_holds_a_nan() {
    let _guard = serial().await;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    store
        .save_earning(&NewEarning {
            platform: "fiat-plat",
            balance: 80.0,
            currency: "EUR",
            date: &today,
            fx_rate_usd: None,
            source: "server",
            earned: None,
            payout_address: None,
            account_id: None,
            collector: false,
            account: None,
        })
        .unwrap();
    let rates = LiveRates::from_rates(cashpilot_pricing::Rates {
        fiat: [("EUR".to_owned(), 0.80), ("XAU".to_owned(), f64::INFINITY)].into(),
        crypto_usd: [("MYST".to_owned(), f64::NAN), ("BTC".to_owned(), 50_000.0)].into(),
    });
    let app = build_metrics_app(Arc::new(store), rates);
    let text = scrape_metrics(&app).await;
    assert_eq!(
        metric_line(
            &text,
            "cashpilot_earnings_balance_usd{platform=\"fiat-plat\"}"
        ),
        Some("cashpilot_earnings_balance_usd{platform=\"fiat-plat\"} 100.0"),
        "a non-finite quote elsewhere must not drop the live EUR rate"
    );
}
