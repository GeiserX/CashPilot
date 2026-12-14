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
    helper::{
        HelperRecord, OsHelperManager, daemon_handoff_to_window_once, daemon_needs_takeover,
        write_helper_record,
    },
    keychain::OsKeychain,
    paths::resolve_app_dir,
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
    let ctx = UpgradeContext {
        app_dir: &app_dir,
        custom_data_dir: data_dir,
        env: &env,
        keychain: &OsKeychain,
        helper: &helper,
        current_exe: &exe,
        current_version: env!("CARGO_PKG_VERSION"),
        legacy_hostname: None,
        self_is_daemon: false,
        stop_timeout: UpgradeContext::default_stop_timeout(),
        stop_poll_interval: UpgradeContext::default_stop_poll(),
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

/// `--daemon` (C1 lead decision):
/// - NEVER stops the OS service job it belongs to.
/// - If started by a 2.x registration before the window ran the takeover, launches
///   the Desktop GUI window ONCE (guarded by a durable marker in `data/`) so the
///   takeover runs at login with no user action, does nothing to user data, and
///   idles cleanly rather than exiting into a KeepAlive / Restart=always loop.
fn run_daemon_cmd(data_dir: Option<&Path>) -> ExitCode {
    let app_dir = match resolve_app_dir(data_dir) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("CashPilotClub Desktop: {err}");
            return ExitCode::FAILURE;
        }
    };
    let exe = current_exe_string();
    let version = env!("CARGO_PKG_VERSION");

    if daemon_needs_takeover(&app_dir, &exe, version) {
        if let Err(err) = daemon_handoff_to_window_once(&app_dir, || {
            let mut cmd = std::process::Command::new(&exe);
            if let Some(dir) = data_dir {
                cmd.arg("--data-dir").arg(dir);
            }
            cmd.spawn()
                .map(|_| ())
                .map_err(|e| format!("failed to launch Desktop window for takeover: {e}"))
        }) {
            eprintln!("CashPilotClub Desktop daemon handoff error: {err}");
        }
        // Idle quietly until the window stops/re-registers this 2.x job.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }

    let _ = write_helper_record(
        &app_dir,
        &HelperRecord {
            version: version.to_owned(),
            exe,
            pid: std::process::id(),
            started: 0,
        },
    );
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
        // Window runs the Desktop 3.0 takeover before opening the UI (C1 lead decision).
        if let Ok(app_dir) = resolve_app_dir(launch.data_dir.as_deref()) {
            let env = current_env_map();
            let helper = OsHelperManager::new(&app_dir);
            let exe = current_exe_string();
            let ctx = UpgradeContext {
                app_dir: &app_dir,
                custom_data_dir: launch.data_dir.as_deref(),
                env: &env,
                keychain: &OsKeychain,
                helper: &helper,
                current_exe: &exe,
                current_version: env!("CARGO_PKG_VERSION"),
                legacy_hostname: None,
                self_is_daemon: false,
                stop_timeout: UpgradeContext::default_stop_timeout(),
                stop_poll_interval: UpgradeContext::default_stop_poll(),
            };
            if let Err(err) = cashpilot_desktop_runtime::upgrade::run_upgrade(&ctx) {
                eprintln!("CashPilotClub Desktop startup refused: {err}");
                return ExitCode::FAILURE;
            }
        }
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
