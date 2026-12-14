mod base_path;
#[cfg(feature = "demo")]
mod demo;

use axum::Router;
use cashpilot_config::{Env, check};
use cashpilot_contracts::VersionInfo;
use cashpilot_health::{Server, run_disposable, version_routes};
use ipnet::IpNet;
use std::process::ExitCode;

fn main() -> ExitCode {
    let env = Env::from_process();
    if let Some(code) = check_command(&env, "") {
        return code;
    }
    // The start runs the same evaluation as check, so both refuse alike.
    let (report, settings) = check::server(&env);
    for finding in report.startup_lines() {
        eprintln!("{finding}");
    }
    let Some(settings) = settings else {
        return ExitCode::FAILURE;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start the runtime");
    let proxies = settings.base_path_proxies;
    let metrics = settings.metrics_enabled;
    match runtime
        .block_on(async { run_disposable::<Server>(configure(proxies, metrics).await).await })
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// `check [--upgrade] [--json]`. Reads the arguments as OS strings, so one
/// that is not UTF-8 is a usage error, and leaves every other command line to
/// its own parser.
fn check_command(env: &Env, hostname: &str) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "check" {
        return None;
    }
    let code = match args
        .map(|arg| arg.into_string())
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(args) => {
            let (output, code) = check::run(check::Role::Server, &args, env, hostname);
            print!("{output}");
            code
        }
        Err(_) => {
            eprintln!("usage: cashpilot-server check [--upgrade] [--json]");
            64
        }
    };
    Some(ExitCode::from(code))
}

async fn configure(proxies: Vec<IpNet>, metrics: bool) -> impl FnOnce(Router) -> Router {
    #[cfg(feature = "demo")]
    let demo = demo::routes().await;
    let version = version_routes(VersionInfo::server(
        env!("CARGO_PKG_VERSION"),
        vec!["protocol_v1".into()],
    ));
    move |routes: Router| {
        let routes = routes.merge(version);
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
    let wrap = configure(Vec::new(), false).await;
    let app = wrap(health);
    for (path, status) in [
        ("/api/health", StatusCode::SERVICE_UNAVAILABLE),
        ("/api/version", StatusCode::OK),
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
        if path == "/api/version" {
            let body = axum::body::to_bytes(response.into_body(), 1024 * 64)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["features"], serde_json::json!(["protocol_v1"]));
        }
    }
}
