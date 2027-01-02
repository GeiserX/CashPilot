//! Integration tests closing the remaining `tests/test_metrics.py` gaps:
//! - `/metrics` is unmounted (404) when `metrics_enabled` is false.
//! - Under a trusted `X-Ingress-Path` prefix, HTTP metric labels use the stripped
//!   route path (`/static/{file}`) and never leak the ingress token.
//! - Live collection emits `cashpilot_collection_runs_total{result="success"|"error"}`,
//!   `cashpilot_collection_platforms_scraped`, and `cashpilot_collection_errors_total{platform}`.

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    routing::get,
};
use cashpilot_collectors_live::{EndpointOverrides, HttpClient};
use cashpilot_config::{Env, ServerSettings, secrets::Secret};
use cashpilot_server::router::{ServerRouterConfig, build_routers, build_routers_with_live_state};
use cashpilot_server_auth::{BearerKeys, SecureCookiePolicy};
use cashpilot_server_jobs::{ServerJobs, jobs::collect::run_collect};
use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::json;
use tokio::net::TcpListener;
use tower::ServiceExt;

async fn scrape_metrics(app: &Router) -> String {
    let resp = app
        .clone()
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn metric_value(text: &str, prefix: &str) -> f64 {
    text.lines()
        .find(|line| line.starts_with(prefix))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|val| val.parse::<f64>().ok())
        .unwrap_or(0.0)
}

#[tokio::test]
async fn metrics_disabled_returns_404_on_live_server() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let app = build_routers(ServerRouterConfig {
        store: Arc::new(store),
        secret_key: Secret::new("metrics-disabled-secret-key-0123456789"),
        bearer: BearerKeys::default(),
        session_epoch: 1.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: Vec::new(),
        metrics_enabled: false,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap()
    .ui;

    let resp = app
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn labels_under_proxy_prefix_are_route_paths_without_ingress_token() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let app = build_routers(ServerRouterConfig {
        store: Arc::new(store),
        secret_key: Secret::new("metrics-ingress-secret-key-0123456789"),
        bearer: BearerKeys::default(),
        session_epoch: 1.0,
        secure_cookie: SecureCookiePolicy::Never,
        base_path_proxies: vec!["172.30.32.2/32".parse().unwrap()],
        metrics_enabled: true,
        fleet_tls_enabled: false,
        collect_interval_minutes: 60,
        trusted_proxy: false,
        scheduler: None,
        rates: None,
        fixed_now: None,
    })
    .unwrap()
    .ui;

    let prefix = "/api/hassio_ingress/SeCrEtToKeN123";
    let peer: SocketAddr = "172.30.32.2:50000".parse().unwrap();
    for asset in ["/static/js/i18n.js", "/static/js/app.js"] {
        let req = Request::builder()
            .uri(format!("{prefix}{asset}"))
            .extension(ConnectInfo(peer))
            .header("X-Ingress-Path", prefix)
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "asset={asset}");
    }

    let text = scrape_metrics(&app).await;
    assert!(
        text.contains("path=\"/static/{file}\""),
        "expected collapsed static path label in:\n{text}"
    );
    assert!(
        !text.contains("SeCrEtToKeN123"),
        "ingress token leaked into /metrics:\n{text}"
    );
    assert!(
        !text.contains("hassio_ingress"),
        "ingress prefix leaked into /metrics:\n{text}"
    );
}

#[tokio::test]
async fn collection_run_emits_success_platforms_scraped_and_platform_error_metrics() {
    let dir = tempfile::tempdir().unwrap();
    let status = Arc::new(AtomicU16::new(200));
    let status_c = Arc::clone(&status);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake_provider = Router::new().route(
        "/api/app_user/get_balance",
        get(move || {
            let code = status_c.load(Ordering::SeqCst);
            async move {
                if code == 200 {
                    (StatusCode::OK, Json(json!({"data": {"balance": 5.25}})))
                } else {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": "upstream down"})),
                    )
                }
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, fake_provider).await;
    });

    let env = Env::from_pairs([("CASHPILOT_DATA_DIR", dir.path().to_str().unwrap())]);
    let settings = ServerSettings::read(&env).into_result().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let store = Arc::new(store);
    let overrides = EndpointOverrides::new().with_base("traffmonetizer", format!("http://{addr}"));
    let jobs = ServerJobs::new(
        (*store).clone(),
        settings,
        HttpClient::default().with_retry_backoff(Duration::ZERO),
        overrides,
    );
    let app = build_routers_with_live_state(
        ServerRouterConfig {
            store: Arc::clone(&store),
            secret_key: Secret::new("metrics-collect-secret-key-0123456789"),
            bearer: BearerKeys::default(),
            session_epoch: 1.0,
            secure_cookie: SecureCookiePolicy::Never,
            base_path_proxies: Vec::new(),
            metrics_enabled: true,
            fleet_tls_enabled: false,
            collect_interval_minutes: 60,
            trusted_proxy: false,
            scheduler: None,
            rates: Some(jobs.rates.clone()),
            fixed_now: None,
        },
        false,
        Some(jobs.fleet.clone()),
        Some(jobs.network_stats.clone()),
    )
    .unwrap()
    .ui;

    store
        .save_deployment("traffmonetizer", "external", "{}")
        .unwrap();
    store
        .set_config("traffmonetizer_token", "live-token-metrics")
        .unwrap();

    let before = scrape_metrics(&app).await;
    let ok_runs_before = metric_value(
        &before,
        "cashpilot_collection_runs_total{result=\"success\"}",
    );
    let err_runs_before =
        metric_value(&before, "cashpilot_collection_runs_total{result=\"error\"}");
    let tm_errs_before = metric_value(
        &before,
        "cashpilot_collection_errors_total{platform=\"traffmonetizer\"}",
    );

    // 1. Successful collection increments result="success" and sets platforms_scraped = 1.
    run_collect(&jobs, None).await;
    let after_ok = scrape_metrics(&app).await;
    assert!(
        metric_value(
            &after_ok,
            "cashpilot_collection_runs_total{result=\"success\"}"
        ) >= ok_runs_before + 1.0,
        "collection_runs_total{{result=\"success\"}} must increment:\n{after_ok}"
    );
    assert_eq!(
        metric_value(&after_ok, "cashpilot_collection_platforms_scraped "),
        1.0,
        "collection_platforms_scraped must be 1.0:\n{after_ok}"
    );

    // 2. Provider failure increments collection_errors_total{platform="traffmonetizer"}
    //    and drops collection_platforms_scraped to 0.0.
    status.store(500, Ordering::SeqCst);
    run_collect(&jobs, None).await;
    let after_provider_err = scrape_metrics(&app).await;
    assert!(
        metric_value(
            &after_provider_err,
            "cashpilot_collection_errors_total{platform=\"traffmonetizer\"}"
        ) >= tm_errs_before + 1.0,
        "collection_errors_total{{platform=\"traffmonetizer\"}} must increment:\n{after_provider_err}"
    );
    assert_eq!(
        metric_value(
            &after_provider_err,
            "cashpilot_collection_platforms_scraped "
        ),
        0.0,
        "collection_platforms_scraped must drop to 0.0 on failed scrape:\n{after_provider_err}"
    );

    // 3. Collection run failure (broken config table) increments result="error".
    store
        .with_connection(|c| c.execute("DROP TABLE config", []))
        .unwrap();
    run_collect(&jobs, None).await;
    let after_run_err = scrape_metrics(&app).await;
    assert!(
        metric_value(
            &after_run_err,
            "cashpilot_collection_runs_total{result=\"error\"}"
        ) >= err_runs_before + 1.0,
        "collection_runs_total{{result=\"error\"}} must increment on failed run:\n{after_run_err}"
    );
}
