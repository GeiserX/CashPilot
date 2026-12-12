mod base_path;
#[cfg(feature = "demo")]
mod demo;

use axum::Router;
use cashpilot_health::{Server, run_disposable};

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let proxies = std::env::var("CASHPILOT_BASE_PATH_PROXIES").unwrap_or_default();
    let metrics = std::env::var("CASHPILOT_METRICS_ENABLED").unwrap_or_default();
    let metrics = matches!(metrics.to_ascii_lowercase().as_str(), "1" | "true" | "yes");
    run_disposable::<Server>(configure(&proxies, metrics).await).await
}

async fn configure(proxies: &str, metrics: bool) -> impl FnOnce(Router) -> Router + '_ {
    #[cfg(feature = "demo")]
    let demo = demo::routes().await;
    move |routes: Router| {
        #[cfg(feature = "demo")]
        let routes = routes.merge(demo);
        base_path::apply(routes, proxies, metrics)
    }
}

#[cfg(all(test, not(feature = "demo")))]
#[tokio::test]
async fn default_build_serves_only_health() {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use tower::ServiceExt;

    let health = cashpilot_health::routes(|| async { None::<(Server, _)> });
    let wrap = configure("", false).await;
    let app = wrap(health);
    for (path, status) in [
        ("/api/health", StatusCode::SERVICE_UNAVAILABLE),
        ("/_demo", StatusCode::NOT_FOUND),
        ("/_demo/dashboard.json", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/summary", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/daily", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/breakdown", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/history", StatusCode::NOT_FOUND),
        ("/_demo/api/earnings/income.csv", StatusCode::NOT_FOUND),
        ("/api/earnings/summary", StatusCode::NOT_FOUND),
        ("/api/earnings/daily", StatusCode::NOT_FOUND),
        ("/api/earnings/breakdown", StatusCode::NOT_FOUND),
        ("/api/earnings/history", StatusCode::NOT_FOUND),
        ("/api/earnings/income.csv", StatusCode::NOT_FOUND),
    ] {
        let request = Request::get(path)
            .header(header::COOKIE, "cp-lang=ar")
            .header(header::ACCEPT_LANGUAGE, "de")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status, "{path}");
        assert!(!response.headers().contains_key(header::CONTENT_LANGUAGE));
        assert!(!response.headers().contains_key(header::VARY));
    }
}
