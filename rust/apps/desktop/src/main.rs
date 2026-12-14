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
use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

fn current_env_map() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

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
    let env = current_env_map();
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

/// `--daemon` (`C1B-SPEC.md`):
/// - Runs `takeover::run(ctx)` at start under `.takeover.lock`.
/// - Never stops its own OS service job, never launches a window, never writes `helper-version`.
/// - Continues as the 3.0 background helper when takeover reaches `done`.
fn run_daemon_cmd(data_dir: Option<&Path>) -> ExitCode {
    let (app_dir, custom_data_dir) = match resolve_app_dir_and_override(data_dir) {
        Ok(res) => res,
        Err(err) => {
            eprintln!("CashPilotClub Desktop: {err}");
            return ExitCode::FAILURE;
        }
    };
    let env = current_env_map();
    let exe = current_exe_string();
    let procs = OsProcessTable;
    let registrar = OsHelperRegistrar::new(&app_dir);
    let clock = SystemClock;
    let ctx = TakeoverContext::new(
        CallerRole::Daemon,
        TargetOs::current(),
        &app_dir,
        custom_data_dir.as_deref(),
        &env,
        std::process::id(),
        OsProcessTable::current_parent_pid(),
        &exe,
        procs.current_start_time_ms(),
        &procs,
        &registrar,
        &OsKeychain,
        &clock,
    );
    match takeover::run(&ctx) {
        Ok(out) if out.state == TakeoverState::Done => {}
        Ok(out) => {
            eprintln!(
                "CashPilotClub Desktop daemon takeover refused ({}): {}",
                out.reason, out.detail
            );
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("CashPilotClub Desktop daemon takeover failed: {err}");
            return ExitCode::FAILURE;
        }
    }

    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

fn run_uninstall_cmd(remove_earners: bool, delete_data: bool, data_dir: Option<&Path>) -> ExitCode {
    let app_dir = match resolve_app_dir(data_dir) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("uninstall-cleanup: could not find the data folder: {err}");
            return ExitCode::FAILURE;
        }
    };
    let helper = OsHelperManager::new(&app_dir);
    let report = run_uninstall(
        &app_dir,
        &UninstallOptions {
            remove_earners,
            delete_data,
        },
        &helper,
        &OsKeychain,
        &LiveUninstallHooks,
    );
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
    // The helper, root jobs and uninstaller also start this executable. Dispatch
    // before touching the webview, the tray or the instance lock.
    let launch = match cli::command(std::env::args_os().skip(1)) {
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
            data_dir,
        }) => return run_uninstall_cmd(remove_earners, delete_data, data_dir.as_deref()),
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
