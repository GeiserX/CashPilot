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
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let health = cashpilot_health::routes(|| async { None::<(Server, _)> });
    let wrap = configure("", false).await;
    let app = wrap(health);
    for (path, status) in [
        ("/api/health", StatusCode::SERVICE_UNAVAILABLE),
        ("/_demo", StatusCode::NOT_FOUND),
        ("/_demo/dashboard.json", StatusCode::NOT_FOUND),
    ] {
        let request = Request::get(path).body(Body::empty()).unwrap();
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            status,
            "{path}"
        );
    }
}
