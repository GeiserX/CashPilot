// Headless builds need a console for Ctrl-C, including combined builds.
#![cfg_attr(
    all(windows, feature = "gui", not(feature = "headless")),
    windows_subsystem = "windows"
)]

#[cfg(feature = "gui")]
mod accounts;
mod cli;
#[cfg(feature = "gui")]
mod dashboard;
#[cfg(feature = "gui")]
mod gui;
#[cfg(feature = "headless")]
mod headless;
#[cfg(any(feature = "gui", test))]
mod tray;

use cashpilot_desktop_runtime::{
    helper::OsHelperManager,
    keychain::OsKeychain,
    paths::{TargetOs, resolve_app_dir, resolve_app_dir_and_override},
    takeover::{
        self, CallerRole, OsHelperRegistrar, OsProcessTable, SystemClock, TakeoverContext,
        TakeoverState,
    },
    uninstall::{LiveUninstallHooks, UninstallOptions, run_uninstall},
    upgrade::{UpgradeContext, run_preflight},
    vm_roles::{VmGuardOnce, check_macvm_root, parse_macvm_args, validate_guard_dir},
};
use std::path::Path;
use std::process::ExitCode;

fn current_exe_string() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

fn run_check_cmd(json: bool, data_dir: Option<&Path>) -> ExitCode {
    let app_dir = match resolve_app_dir(data_dir) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("CashPilotClub Desktop: {err}");
            return ExitCode::from(1);
        }
    };
    let env = match cashpilot_desktop_runtime::config::current_env_map_for_cli(data_dir) {
        Ok(env) => env,
        Err(err) => {
            eprintln!("CashPilotClub Desktop: {err}");
            return ExitCode::from(1);
        }
    };
    let helper = OsHelperManager::new(&app_dir);
    let exe = current_exe_string();
    let ctx = UpgradeContext::new(
        &app_dir,
        data_dir,
        &env,
        &OsKeychain,
        &helper,
        &exe,
        env!("CARGO_PKG_VERSION"),
        None,
        false,
    );
    let report = run_preflight(&ctx);
    if json {
        if let Ok(out) = serde_json::to_string_pretty(&report) {
            println!("{out}");
        }
    } else {
        println!("App folder: {}", report.app_dir);
        for step in &report.planned_steps {
            println!("  step: {step}");
        }
        for f in &report.findings {
            println!("  [{}] {}: {}", f.level, f.code, f.message);
        }
    }
    ExitCode::from(report.exit_code)
}

/// `--daemon` (`C1B-SPEC.md`, Finding 5):
/// - Runs `takeover::run(ctx)` at start under `.takeover.lock`.
/// - Never stops its own OS service job, never launches a window, never writes `helper-version`.
/// - On refusal, idles with exponential backoff (30s -> 60s -> 120s -> 300s cap) rather than
///   exiting with FAILURE into a launchd KeepAlive / systemd Restart=always storm.
/// - After takeover it hands over to [`run_background_workload`]. This build has no 4.0
///   background workload yet, so the daemon only holds the supervisor slot; no release
///   ships this binary until the workload lands (`tests/release_gate.rs`).
fn run_daemon_cmd(data_dir: Option<&Path>) -> ExitCode {
    let (app_dir, custom_data_dir) = match resolve_app_dir_and_override(data_dir) {
        Ok(res) => res,
        Err(err) => {
            eprintln!("CashPilotClub Desktop: {err}");
            return ExitCode::FAILURE;
        }
    };
    let env = match cashpilot_desktop_runtime::config::current_env_map_for_cli(data_dir) {
        Ok(env) => env,
        Err(err) => {
            eprintln!("CashPilotClub Desktop: {err}");
            return ExitCode::FAILURE;
        }
    };
    let exe = current_exe_string();
    let procs = OsProcessTable::new();
    let registrar = OsHelperRegistrar::new(&app_dir);
    let clock = SystemClock;

    let _ = takeover::run_daemon_with_backoff(
        || {
            run_daemon_attempt(
                || {
                    let own_start_time_ms = procs.current_start_time_ms()?;
                    let ctx = TakeoverContext::new(
                        CallerRole::Daemon,
                        TargetOs::current(),
                        &app_dir,
                        custom_data_dir.as_deref(),
                        &env,
                        std::process::id(),
                        OsProcessTable::current_parent_pid(),
                        &exe,
                        own_start_time_ms,
                        &procs,
                        &registrar,
                        &OsKeychain,
                        &clock,
                    );
                    takeover::run(&ctx)
                },
                |msg| eprintln!("{msg}"),
            )
        },
        std::thread::sleep,
        None,
    );

    run_background_workload()
}

/// Run one daemon takeover attempt, logging any error (including `current_start_time_ms`
/// failures) or refusal before the backoff loop sleeps and retries.
fn run_daemon_attempt<F, L>(attempt: F, mut log_err: L) -> Result<takeover::TakeoverOutcome, String>
where
    F: FnOnce() -> Result<takeover::TakeoverOutcome, String>,
    L: FnMut(&str),
{
    let out = attempt().inspect_err(|err| {
        log_err(&format!(
            "CashPilotClub Desktop daemon takeover failed: {err} — idling with backoff"
        ));
    })?;
    if out.state != TakeoverState::Done {
        log_err(&format!(
            "CashPilotClub Desktop daemon takeover refused ({}): {} — idling with backoff",
            out.reason, out.detail
        ));
    }
    Ok(out)
}

/// The continuation of the 4.0 daemon after takeover. The background workload (earner
/// supervision, collection, fleet heartbeat) is a separate lane; until it lands the
/// daemon says so once and holds the supervisor slot, because exiting would make
/// KeepAlive / Restart=always start it again in a loop.
fn run_background_workload() -> ExitCode {
    eprintln!(
        "CashPilotClub Desktop daemon: takeover finished; this build has no background workload, holding the helper slot"
    );
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

fn run_uninstall_cmd(opts: UninstallOptions, data_dir: Option<&Path>) -> ExitCode {
    let app_dir = match resolve_app_dir(data_dir) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("uninstall-cleanup: could not find the data folder: {err}");
            return ExitCode::FAILURE;
        }
    };
    let helper = OsHelperManager::new(&app_dir);
    let report = run_uninstall(&app_dir, &opts, &helper, &OsKeychain, &LiveUninstallHooks);
    for line in &report.lines {
        println!("{line}");
    }
    for fail in &report.failures {
        eprintln!("uninstall-cleanup: {fail}");
    }
    ExitCode::from(report.exit_code)
}

/// `--macvm <role>` (M5): validates root & arguments, then fails closed (exit 2)
/// until the macOS Secure VM daemon/admin implementation is ported. Never prints
/// `{"removed":true}` without removing anything.
fn run_macvm_cmd(role: &str, args: &[String]) -> ExitCode {
    #[cfg(unix)]
    let is_root = std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "0");
    #[cfg(not(unix))]
    let is_root = false;

    if let Err(msg) = check_macvm_root(is_root) {
        eprintln!("{msg}");
        return ExitCode::from(2);
    }
    if let Err(msg) = parse_macvm_args(role, args, env!("CARGO_PKG_VERSION")) {
        eprintln!("macvm: {msg}");
        return ExitCode::from(2);
    }
    eprintln!(
        "macvm: --macvm {role} is not implemented in this build; leaving installed Secure VM components untouched"
    );
    ExitCode::from(2)
}

/// `--vm-guard <dir> [--once boot|pass]` (M5): validates OS, allowlisted dir,
/// and `--once`, then fails closed (exit 2). NEVER creates `C:\ProgramData\CashPilot`.
fn run_vm_guard_cmd(dir: &str, once: Option<&str>) -> ExitCode {
    if !cfg!(target_os = "windows") {
        eprintln!("vm-guard: Windows Secure VM guard is only supported on Windows");
        return ExitCode::from(2);
    }
    if let Err(msg) = validate_guard_dir(dir) {
        eprintln!("vm-guard: {msg}");
        return ExitCode::from(2);
    }
    if let Err(msg) = VmGuardOnce::parse(once) {
        eprintln!("vm-guard: {msg}");
        return ExitCode::from(2);
    }
    eprintln!(
        "vm-guard: Windows Secure VM guard is not implemented in this build; leaving installed guard task untouched"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    // Parse CLI arguments once so startup process registration and command dispatch
    // always resolve the exact same `--data-dir` / `-data-dir` directory.
    let parsed = cli::command(std::env::args_os().skip(1));

    // Finding 3: Record this 3.0 process into `.takeover.run/3x-processes.json` as the
    // very first step of `main()` for EVERY mode (window, daemon, --check,
    // --uninstall-cleanup, headless/disposable, and single-instance second process)
    // so a concurrent takeover scan can never mistake us for a 2.x helper.
    let early_data_dir = parsed.as_ref().ok().and_then(cli::Command::data_dir);
    if let Ok(app_dir) = resolve_app_dir(early_data_dir)
        && app_dir.exists()
    {
        let _ = takeover::record_current_process_at_startup(&app_dir);
    }

    // The helper, root jobs and uninstaller also start this executable. Dispatch
    // before touching the webview, the tray or the instance lock.
    let launch = match parsed {
        Ok(cli::Command::Window(launch)) => launch,
        #[cfg(feature = "headless")]
        Ok(cli::Command::Disposable) => {
            return match headless::run() {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    eprintln!("CashPilotClub Desktop: {message}");
                    ExitCode::FAILURE
                }
            };
        }
        Ok(cli::Command::Daemon { data_dir }) => return run_daemon_cmd(data_dir.as_deref()),
        Ok(cli::Command::Check {
            upgrade: _,
            json,
            data_dir,
        }) => return run_check_cmd(json, data_dir.as_deref()),
        Ok(cli::Command::UninstallCleanup {
            remove_earners,
            delete_data,
            delete_shared_keychain,
            remove_all_desktop_containers,
            remove_account_helper,
            data_dir,
        }) => {
            return run_uninstall_cmd(
                UninstallOptions {
                    remove_earners,
                    delete_data,
                    delete_shared_keychain,
                    remove_all_desktop_containers,
                    remove_account_helper,
                },
                data_dir.as_deref(),
            );
        }
        Ok(cli::Command::MacVm { role, args }) => return run_macvm_cmd(&role, &args),
        Ok(cli::Command::VmGuard { dir, once }) => return run_vm_guard_cmd(&dir, once.as_deref()),
        Err(mode) => {
            eprintln!("CashPilotClub Desktop: --{mode} is unsupported in this build");
            return ExitCode::from(2);
        }
    };

    #[cfg(feature = "gui")]
    {
        // The window runs `takeover::run` inside `gui::run` right after the
        // single-instance check (`C1B-SPEC.md`).
        match gui::run(launch) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => {
                eprintln!("CashPilotClub Desktop could not start the local window");
                ExitCode::FAILURE
            }
        }
    }

    #[cfg(not(feature = "gui"))]
    {
        let _ = launch;
        eprintln!("CashPilotClub Desktop requires the gui feature and the built web client");
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r10_daemon_attempt_logs_start_time_error_before_backoff() {
        let mut logged = Vec::new();
        let res = run_daemon_attempt(
            || Err("cannot read process start time".to_owned()),
            |msg| logged.push(msg.to_owned()),
        );
        assert!(res.is_err());
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert!(
            logged[0].contains("cannot read process start time"),
            "{logged:?}"
        );
    }
}
