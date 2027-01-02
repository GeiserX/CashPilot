//! End-to-end parity tests proving `/metrics`, Dashboard (`/api/earnings/summary`),
//! Payouts (`POST /api/earnings/payouts`, `GET /api/services/{slug}/payout-progress`)
//! and `GET /api/exchange-rates` share the same `LiveRates` cache and 3.x `to_usd`
//! conversion (`Rates::server_to_usd`), including a `0.0` crypto quote and missing-quote
//! fallbacks.
use std::sync::Arc;

use axum::{
    Json, Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    routing::get,
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::secrets::Secret;
use cashpilot_server::router::{ServerRouterConfig, build_routers};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::LiveRates;
use cashpilot_store_server::{NewEarning, OpenOptions, ServerStore};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

const ADMIN_KEY: &str = "cp-live-rates-parity-admin-key-0123456789";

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

fn build_app(store: Arc<ServerStore>, rates: Option<LiveRates>) -> Router {
    build_routers(ServerRouterConfig {
        store,
        secret_key: Secret::new(["live", "-", "rates", "-", "parity", "-", "secret"].concat()),
        bearer: BearerKeys {
            admin: Some(Secret::new(ADMIN_KEY.to_owned())),
            ..BearerKeys::default()
        },
        session_epoch: 1.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: true,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates,
        fixed_now: None,
    })
    .unwrap()
    .ui
}

async fn get_metrics(app: &Router) -> String {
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

fn metric_value(body: &str, name: &str) -> Option<f64> {
    let prefix = format!("{name} ");
    body.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .and_then(|v| v.trim().parse::<f64>().ok())
}

async fn authed_json(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {ADMIN_KEY}"));
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

fn seed_holdings(store: &ServerStore, today: &str) {
    for (platform, balance, currency, fx_rate_usd) in [
        ("mysterium", 20.0, "MYST", Some(0.05)),
        ("honeygain", 80.0, "EUR", Some(1.0)),
        ("ocean", 2.0, "BTC", Some(50_000.0)),
        ("herominers-kas", 100.0, "KAS", Some(0.10)),
        ("supportxmr", 5.0, "XMR", None),
        ("grass", 1000.0, "GRASS", None),
    ] {
        store
            .save_earning(&NewEarning {
                platform,
                balance,
                currency,
                date: today,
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
}

async fn refresh_mock_quotes(rates: &LiveRates) {
    // MYST = 0.25 (live overrides stored 0.05 -> 20 * 0.25 = 5.0)
    // KAS  = 0.0  (0 crypto quote still prices at 0.0, NOT stored 10.0)
    // EUR  = 0.80 (live fiat overrides stored 1.0 -> 80 / 0.80 = 100.0)
    // BTC, XMR omitted (BTC falls back to stored 100000.0; XMR stays unpriced)
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mock = spawn_mock(
        Router::new()
            .route(
                "/api/v3/simple/price",
                get(|| async {
                    Json(json!({
                        "mysterium": { "usd": 0.25 },
                        "kaspa": { "usd": 0.0 }
                    }))
                }),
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
}

/// Dashboard (`/api/earnings/summary`) and `/metrics` must agree on the exact same
/// live quote set, including a `0.0` crypto quote and missing-quote fallbacks.
#[tokio::test]
async fn dashboard_and_metrics_agree_on_live_quotes_zero_crypto_and_fallback() {
    let _guard = serial().await;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    seed_holdings(&store, &today);
    let store = Arc::new(store);

    let rates = LiveRates::new();
    let app = build_app(Arc::clone(&store), Some(rates.clone()));
    // Refresh AFTER router construction to prove live sharing, not a startup copy.
    refresh_mock_quotes(&rates).await;

    let metrics = get_metrics(&app).await;
    let metrics_total = metric_value(&metrics, "cashpilot_earnings_total_usd").unwrap();
    assert_eq!(
        metric_value(
            &metrics,
            r#"cashpilot_earnings_balance_usd{platform="mysterium"}"#
        ),
        Some(5.0)
    );
    assert_eq!(
        metric_value(
            &metrics,
            r#"cashpilot_earnings_balance_usd{platform="honeygain"}"#
        ),
        Some(100.0)
    );
    assert_eq!(
        metric_value(
            &metrics,
            r#"cashpilot_earnings_balance_usd{platform="ocean"}"#
        ),
        Some(100_000.0)
    );
    assert_eq!(
        metric_value(
            &metrics,
            r#"cashpilot_earnings_balance_usd{platform="herominers-kas"}"#
        ),
        Some(0.0)
    );
    assert_eq!(metrics_total, 100_105.0);

    let (status, summary) = authed_json(&app, Method::GET, "/api/earnings/summary", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        summary["total"].as_f64(),
        Some(metrics_total),
        "dashboard total must match /metrics total ({metrics_total}), got {summary}"
    );
    assert_eq!(
        summary["unpriced_platforms"],
        json!(["supportxmr"]),
        "KAS=0.0 must be priced, BTC must fall back to stored rate, GRASS is unpriced by design"
    );
}

/// Payouts (`POST /api/earnings/payouts`, `GET /api/services/{slug}/payout-progress`)
/// and `/metrics` must agree on the same live quote set, including `0.0` crypto and
/// missing-quote fallback (`fx_rate_usd: null`, `priced: false`).
#[tokio::test]
async fn payouts_and_metrics_agree_on_live_quotes_zero_crypto_and_fallback() {
    let _guard = serial().await;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    seed_holdings(&store, &today);
    let store = Arc::new(store);

    let rates = LiveRates::new();
    let app = build_app(Arc::clone(&store), Some(rates.clone()));
    refresh_mock_quotes(&rates).await;

    let metrics = get_metrics(&app).await;
    let metrics_myst = metric_value(
        &metrics,
        r#"cashpilot_earnings_balance_usd{platform="mysterium"}"#,
    )
    .unwrap();
    let metrics_kas = metric_value(
        &metrics,
        r#"cashpilot_earnings_balance_usd{platform="herominers-kas"}"#,
    )
    .unwrap();
    let metrics_eur = metric_value(
        &metrics,
        r#"cashpilot_earnings_balance_usd{platform="honeygain"}"#,
    )
    .unwrap();

    // 1. MYST payout priced at live 0.25 -> 20 * 0.25 == metrics MYST balance (5.0).
    let (status, body) = authed_json(
        &app,
        Method::POST,
        "/api/earnings/payouts",
        Some(json!({ "platform": "mysterium", "amount": 20.0, "currency": "MYST" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "mysterium payout failed: {body}");
    assert_eq!(body["priced"], json!(true), "MYST must be priced: {body}");

    // 2. KAS payout priced at live 0.0 -> 100 * 0.0 == metrics KAS balance (0.0).
    let (status, body) = authed_json(
        &app,
        Method::POST,
        "/api/earnings/payouts",
        Some(json!({ "platform": "herominers-kas", "amount": 100.0, "currency": "KAS" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "kas payout failed: {body}");
    assert_eq!(
        body["priced"],
        json!(true),
        "0.0 crypto quote must still price manual payout like 3.x: {body}"
    );

    // 3. EUR payout priced at live 1/0.80 = 1.25 -> 80 * 1.25 == metrics EUR balance (100.0).
    let (status, body) = authed_json(
        &app,
        Method::POST,
        "/api/earnings/payouts",
        Some(json!({ "platform": "honeygain", "amount": 80.0, "currency": "EUR" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "eur payout failed: {body}");
    assert_eq!(body["priced"], json!(true), "EUR must be priced: {body}");

    // 4. BTC payout with missing quote -> unpriced (`fx_rate_usd: null`, `priced: false`).
    let (status, body) = authed_json(
        &app,
        Method::POST,
        "/api/earnings/payouts",
        Some(json!({ "platform": "ocean", "amount": 2.0, "currency": "BTC" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "btc payout failed: {body}");
    assert_eq!(
        body["priced"],
        json!(false),
        "missing BTC quote must stay unpriced: {body}"
    );

    // Verify stored fx_rate_usd values match /metrics valuations.
    let (status, history) = authed_json(&app, Method::GET, "/api/earnings/payouts", None).await;
    assert_eq!(status, StatusCode::OK);
    let confirmed = history["confirmed"].as_array().unwrap();
    let fx_of = |platform: &str| {
        confirmed
            .iter()
            .find(|row| row["platform"] == platform)
            .and_then(|row| row["fx_rate_usd"].as_f64())
    };
    assert_eq!(fx_of("mysterium").map(|fx| 20.0 * fx), Some(metrics_myst));
    assert_eq!(
        fx_of("herominers-kas").map(|fx| 100.0 * fx),
        Some(metrics_kas)
    );
    assert_eq!(fx_of("honeygain").map(|fx| 80.0 * fx), Some(metrics_eur));
    assert_eq!(fx_of("ocean"), None);

    // 5. Payout progress for honeygain (balance in EUR, catalog min 20 USD) must convert
    //    20 USD to 16 EUR using live EUR=0.80.
    let (status, progress) = authed_json(
        &app,
        Method::GET,
        "/api/services/honeygain/payout-progress",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "payout-progress failed: {progress}");
    assert_eq!(
        progress["min_amount"].as_f64(),
        Some(16.0),
        "20 USD minimum in EUR at 0.80 EUR/USD must be 16.0 EUR, got {progress}"
    );
}

/// `GET /api/exchange-rates` and `/metrics` must serve the exact same live quotes
/// (including `0.0` crypto, omitted missing quotes, and per-source staleness).
#[tokio::test]
async fn exchange_rates_endpoint_and_metrics_agree_on_live_quotes_and_staleness() {
    let _guard = serial().await;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    seed_holdings(&store, &today);
    let store = Arc::new(store);

    let rates = LiveRates::new();
    let app = build_app(Arc::clone(&store), Some(rates.clone()));

    // Before refresh: USD-only, all staleness flags true, last_updated == 0.
    let (status, before) = authed_json(&app, Method::GET, "/api/exchange-rates", None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "expected 200 before refresh: {before}"
    );
    assert_eq!(before["fiat"], json!({ "USD": 1.0 }));
    assert_eq!(before["crypto_usd"], json!({}));
    assert_eq!(before["last_updated"].as_f64(), Some(0.0));
    assert_eq!(before["stale"], json!(true));
    assert_eq!(before["crypto_stale"], json!(true));
    assert_eq!(before["fiat_stale"], json!(true));

    // After refresh: quotes and freshness match /metrics.
    refresh_mock_quotes(&rates).await;
    let (status, after) = authed_json(&app, Method::GET, "/api/exchange-rates", None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "expected 200 after refresh: {after}"
    );
    assert_eq!(after["fiat"]["USD"].as_f64(), Some(1.0));
    assert_eq!(after["fiat"]["EUR"].as_f64(), Some(0.80));
    assert_eq!(after["crypto_usd"]["MYST"].as_f64(), Some(0.25));
    assert_eq!(after["crypto_usd"]["KAS"].as_f64(), Some(0.0));
    assert!(after["crypto_usd"].get("BTC").is_none());
    assert!(after["last_updated"].as_f64().is_some_and(|t| t > 0.0));
    assert_eq!(after["stale"], json!(false));
    assert_eq!(after["crypto_stale"], json!(false));
    assert_eq!(after["fiat_stale"], json!(false));

    let metrics = get_metrics(&app).await;
    assert_eq!(
        metric_value(
            &metrics,
            r#"cashpilot_earnings_balance_usd{platform="mysterium"}"#
        ),
        Some(20.0 * after["crypto_usd"]["MYST"].as_f64().unwrap())
    );
    assert_eq!(
        metric_value(
            &metrics,
            r#"cashpilot_earnings_balance_usd{platform="herominers-kas"}"#
        ),
        Some(100.0 * after["crypto_usd"]["KAS"].as_f64().unwrap())
    );
    assert_eq!(
        metric_value(
            &metrics,
            r#"cashpilot_earnings_balance_usd{platform="honeygain"}"#
        ),
        Some(80.0 / after["fiat"]["EUR"].as_f64().unwrap())
    );

    // Partial failure: CoinGecko 200 + Frankfurter 500 -> crypto fresh, fiat stale, aggregate stale.
    let partial_rates = LiveRates::new();
    let partial_mock = spawn_mock(
        Router::new()
            .route(
                "/api/v3/simple/price",
                get(|| async { Json(json!({ "mysterium": { "usd": 0.25 } })) }),
            )
            .route(
                "/v2/rates",
                get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            ),
    )
    .await;
    partial_rates
        .refresh(
            &HttpClient::default(),
            &EndpointOverrides::new()
                .with_base("exchange_rates", &partial_mock)
                .with_base("exchange_rates_fiat", &partial_mock),
        )
        .await;
    let partial_app = build_app(Arc::clone(&store), Some(partial_rates));
    let (status, partial) =
        authed_json(&partial_app, Method::GET, "/api/exchange-rates", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(partial["crypto_stale"], json!(false));
    assert_eq!(partial["fiat_stale"], json!(true));
    assert_eq!(partial["stale"], json!(true));
    assert_eq!(partial["last_updated"].as_f64(), Some(0.0));
}

/// Test configuration `rates: None` must keep working across all four surfaces,
/// behaving identically to an empty `LiveRates`.
#[tokio::test]
async fn rates_none_configuration_works_across_all_surfaces() {
    let _guard = serial().await;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    seed_holdings(&store, &today);
    let store = Arc::new(store);

    let app = build_app(Arc::clone(&store), None);

    // /metrics falls back to stored priced_usd: 1.0 + 80.0 + 100000.0 + 10.0 = 100091.0.
    let metrics = get_metrics(&app).await;
    let metrics_total = metric_value(&metrics, "cashpilot_earnings_total_usd").unwrap();
    assert_eq!(metrics_total, 100_091.0);

    // Dashboard agrees with /metrics.
    let (status, summary) = authed_json(&app, Method::GET, "/api/earnings/summary", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["total"].as_f64(), Some(metrics_total));

    // Manual non-USD payout stays unpriced.
    let (status, payout) = authed_json(
        &app,
        Method::POST,
        "/api/earnings/payouts",
        Some(json!({ "platform": "mysterium", "amount": 5.0, "currency": "MYST" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(payout["priced"], json!(false));

    // /api/exchange-rates reports empty USD-only stale cache.
    let (status, fx) = authed_json(&app, Method::GET, "/api/exchange-rates", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fx["fiat"], json!({ "USD": 1.0 }));
    assert_eq!(fx["crypto_usd"], json!({}));
    assert_eq!(fx["stale"], json!(true));
}

#[tokio::test]
async fn exchange_rates_v2_exposes_fiat_decimals_dates_source_and_filters_non_fiat() {
    let _guard = serial().await;

    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let rates = LiveRates::new();
    let app = build_app(Arc::clone(&store), Some(rates.clone()));

    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let today_clone = today.clone();
    let mock = spawn_mock(
        Router::new()
            .route(
                "/api/v3/simple/price",
                get(|| async { Json(json!({ "mysterium": { "usd": 0.25 } })) }),
            )
            .route(
                "/v2/rates",
                get(move || {
                    let day = today_clone.clone();
                    async move {
                        Json(json!([
                            {"date": day, "base": "USD", "quote": "EUR", "rate": 0.90},
                            {"date": day, "base": "USD", "quote": "JPY", "rate": 150.0},
                            {"date": day, "base": "USD", "quote": "KWD", "rate": 0.31},
                            {"date": day, "base": "USD", "quote": "BTC", "rate": 0.00002},
                            {"date": day, "base": "USD", "quote": "XAU", "rate": 0.0004},
                            {"date": day, "base": "USD", "quote": "XDR", "rate": 0.75}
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

    let (status, fx) = authed_json(&app, Method::GET, "/api/exchange-rates", None).await;
    assert_eq!(status, StatusCode::OK);
    // Existing keys preserved.
    assert_eq!(fx["fiat"]["USD"].as_f64(), Some(1.0));
    assert_eq!(fx["fiat"]["EUR"].as_f64(), Some(0.90));
    assert_eq!(fx["fiat"]["JPY"].as_f64(), Some(150.0));
    assert_eq!(fx["fiat"]["KWD"].as_f64(), Some(0.31));
    assert!(fx["fiat"].get("BTC").is_none());
    assert!(fx["fiat"].get("XAU").is_none());
    assert!(fx["fiat"].get("XDR").is_none());
    assert_eq!(fx["crypto_usd"]["MYST"].as_f64(), Some(0.25));
    assert_eq!(fx["stale"], json!(false));
    assert_eq!(fx["fiat_stale"], json!(false));
    assert_eq!(fx["crypto_stale"], json!(false));
    // New additive v2 keys.
    assert_eq!(fx["fiat_source"], json!("frankfurter_v2"));
    assert_eq!(fx["fiat_decimals"]["USD"], json!(2));
    assert_eq!(fx["fiat_decimals"]["EUR"], json!(2));
    assert_eq!(fx["fiat_decimals"]["JPY"], json!(0));
    assert_eq!(fx["fiat_decimals"]["KWD"], json!(3));
    assert_eq!(fx["fiat_dates"]["EUR"], json!(today));
    assert_eq!(fx["fiat_dates"]["JPY"], json!(today));
    assert_eq!(fx["fiat_dates"]["KWD"], json!(today));
}
