mod base_path;

use cashpilot_health::{Server, run_disposable};

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    run_disposable::<Server>(|routes| {
        let proxies = std::env::var("CASHPILOT_BASE_PATH_PROXIES").unwrap_or_default();
        let metrics = std::env::var("CASHPILOT_METRICS_ENABLED").unwrap_or_default();
        base_path::apply(
            routes,
            &proxies,
            matches!(metrics.to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        )
    })
    .await
}
