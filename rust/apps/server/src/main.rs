mod base_path;
#[cfg(feature = "demo")]
mod demo;

use axum::Router;
use cashpilot_config::{Env, Redacted, ServerSettings, check};
use cashpilot_health::{Server, run_disposable};
use cashpilot_store_server::restore_backup;
use ipnet::IpNet;
use std::process::ExitCode;

fn main() -> ExitCode {
    let env = Env::from_process();
    if let Some(code) = check_command(&env, "") {
        return code;
    }
    if let Some(code) = restore_backup_command(&env) {
        return code;
    }
    // N5: A bare start (without --disposable) must NOT open the store, create backups, or upgrade
    // until B17b part3 adds the serve loop. Gate before check::server so data_dir stays untouched.
    if !std::env::args_os().skip(1).any(|a| a == "--disposable") {
        eprintln!("usage: cashpilot-server <check|restore-backup|--disposable>");
        return ExitCode::from(64);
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

/// `restore-backup <name>` (e.g. `restore-backup pre-4.0.0`).
/// Resolves `data_dir` through the same `ServerSettings` schema parser as normal startup.
fn restore_backup_command(env: &Env) -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "restore-backup" {
        return None;
    }
    let Some(name) = args.next().and_then(|s| s.into_string().ok()) else {
        eprintln!("usage: cashpilot-server restore-backup <backup-name>");
        return Some(ExitCode::from(64));
    };
    if args.next().is_some() {
        eprintln!("usage: cashpilot-server restore-backup <backup-name>");
        return Some(ExitCode::from(64));
    }
    let data_dir = ServerSettings::read(env).data_dir;
    let display_dir = data_dir.display().to_string();
    match restore_backup(&data_dir, &name) {
        Ok(manifest) => {
            println!(
                "Restored backup '{}' ({} files) into {}",
                manifest.name,
                manifest.files.len(),
                Redacted(&display_dir)
            );
            Some(ExitCode::SUCCESS)
        }
        Err(error) => {
            let msg = error.to_string();
            eprintln!("restore-backup failed: {}", Redacted(&msg));
            Some(ExitCode::FAILURE)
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
    let wrap = configure(Vec::new(), false).await;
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
