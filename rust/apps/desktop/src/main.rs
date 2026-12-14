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
    helper::{HelperRecord, OsHelperManager, write_helper_record},
    keychain::OsKeychain,
    paths::resolve_app_dir,
    uninstall::{LiveUninstallHooks, UninstallOptions, run_uninstall},
    upgrade::{FaultPoint, UpgradeContext, run_preflight, run_upgrade},
    vm_roles::{
        MacVmRole, VmGuardOnce, append_rotating_guard_log, check_macvm_root, parse_macvm_args,
        validate_guard_dir,
    },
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
    let ctx = UpgradeContext {
        app_dir: &app_dir,
        env: &env,
        keychain: &OsKeychain,
        helper: &helper,
        current_exe: &exe,
        current_version: env!("CARGO_PKG_VERSION"),
        legacy_hostname: None,
        available_disk_bytes: None,
        fault: FaultPoint::None,
    };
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

fn run_daemon_cmd(data_dir: Option<&Path>) -> ExitCode {
    let app_dir = match resolve_app_dir(data_dir) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("CashPilotClub Desktop: {err}");
            return ExitCode::FAILURE;
        }
    };
    let exe = current_exe_string();
    let env = current_env_map();
    let helper = OsHelperManager::new(&app_dir);
    let ctx = UpgradeContext {
        app_dir: &app_dir,
        env: &env,
        keychain: &OsKeychain,
        helper: &helper,
        current_exe: &exe,
        current_version: env!("CARGO_PKG_VERSION"),
        legacy_hostname: None,
        available_disk_bytes: None,
        fault: FaultPoint::None,
    };
    if let Err(err) = run_upgrade(&ctx) {
        eprintln!("CashPilotClub Desktop daemon startup refused: {err}");
        return ExitCode::FAILURE;
    }
    let _ = write_helper_record(
        &app_dir,
        &HelperRecord {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            exe,
            pid: std::process::id(),
            started: 0,
        },
    );
    ExitCode::SUCCESS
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
    let parsed = match parse_macvm_args(role, args, env!("CARGO_PKG_VERSION")) {
        Ok(role) => role,
        Err(msg) => {
            eprintln!("macvm: {msg}");
            return ExitCode::from(2);
        }
    };
    match parsed {
        MacVmRole::Daemon | MacVmRole::Install { .. } => ExitCode::SUCCESS,
        MacVmRole::Remove { .. } => {
            println!("{{\"removed\":true}}");
            ExitCode::SUCCESS
        }
    }
}

fn run_vm_guard_cmd(dir: &str, once: Option<&str>) -> ExitCode {
    if !cfg!(target_os = "windows") {
        eprintln!("vm-guard: Windows Secure VM guard is only supported on Windows");
        return ExitCode::from(2);
    }
    let valid_dir = match validate_guard_dir(dir) {
        Ok(d) => d,
        Err(msg) => {
            eprintln!("vm-guard: {msg}");
            return ExitCode::from(2);
        }
    };
    let mode = match VmGuardOnce::parse(once) {
        Ok(m) => m,
        Err(msg) => {
            eprintln!("vm-guard: {msg}");
            return ExitCode::from(2);
        }
    };
    let _ = append_rotating_guard_log(
        Path::new(&valid_dir),
        &format!("vm-guard invoked ({mode:?})"),
        cashpilot_desktop_runtime::vm_roles::MAX_GUARD_LOG_BYTES,
    );
    ExitCode::SUCCESS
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
    match gui::run(launch) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("CashPilotClub Desktop could not start the local window");
            ExitCode::FAILURE
        }
    }

    #[cfg(not(feature = "gui"))]
    {
        let _ = launch;
        eprintln!("CashPilotClub Desktop requires the gui feature and the built web client");
        ExitCode::FAILURE
    }
}
