use cashpilot_health::{Worker, run_disposable};

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    run_disposable::<Worker>(std::convert::identity).await
}
