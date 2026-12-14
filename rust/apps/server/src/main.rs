mod base_path;
#[cfg(feature = "demo")]
mod demo;

use axum::Router;
use cashpilot_config::{Env, check};
use cashpilot_health::{Server, run_disposable};
use cashpilot_store_server::{OpenOptions, ServerStore, restore_backup};
use ipnet::IpNet;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let env = Env::from_process();
    if let Some(code) = check_command(&env, "") {
        return code;
    }
    if let Some(code) = restore_backup_command(&env) {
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
    let disposable = std::env::args_os().skip(1).any(|a| a == "--disposable");
    if !disposable {
        let key_file = env
            .raw("CASHPILOT_ENCRYPTION_KEY_FILE")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let key_env = env
            .raw("CASHPILOT_ENCRYPTION_KEY")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let opts = OpenOptions {
            key_file_env: key_file.as_deref(),
            key_env,
            allow_ephemeral_key: settings.allow_ephemeral_key,
            accept_unreadable_credentials: settings.accept_unreadable_credentials,
        };
        match ServerStore::open(&settings.common.data_dir, opts) {
            Ok((store, open_report)) => {
                for warning in &open_report.key_warnings {
                    eprintln!("warning: {warning}");
                }
                if !open_report.upgrade.removed_inert_keys.is_empty() {
                    eprintln!(
                        "removed inert config keys: {}",
                        open_report.upgrade.removed_inert_keys.join(", ")
                    );
                }
                if let Some(tok) = env
                    .raw("CASHPILOT_UMBREL_SETUP_TOKEN")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && let Err(error) = store.seed_setup_token_if_no_users(tok, "")
                {
                    eprintln!("could not seed setup token: {error}");
                    return ExitCode::FAILURE;
                }
            }
            Err(error) => {
                eprintln!("server data initialization failed: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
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
    let data_dir = env
        .raw("CASHPILOT_DATA_DIR")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| PathBuf::from("/data"), PathBuf::from);
    match restore_backup(&data_dir, &name) {
        Ok(manifest) => {
            println!(
                "Restored backup '{}' ({} files) into {}",
                manifest.name,
                manifest.files.len(),
                data_dir.display()
            );
            Some(ExitCode::SUCCESS)
        }
        Err(error) => {
            eprintln!("restore-backup failed: {error}");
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
