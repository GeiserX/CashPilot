// Headless builds need a console for Ctrl-C, including combined builds.
#![cfg_attr(
    all(windows, feature = "gui", not(feature = "headless")),
    windows_subsystem = "windows"
)]

mod cli;
#[cfg(feature = "gui")]
mod deploy;
#[cfg(feature = "gui")]
mod fleet;
#[cfg(feature = "gui")]
mod gui;
#[cfg(feature = "headless")]
mod headless;
#[cfg(feature = "gui")]
mod money;
#[cfg(feature = "gui")]
mod services;
#[cfg(feature = "gui")]
mod shell;
#[cfg(feature = "gui")]
mod system;
#[cfg(any(feature = "gui", test))]
mod tray;

use cashpilot_desktop_runtime::{
    handover::{
        folder,
        old_vm::{self, OsVmHost, VmHost},
    },
    helper::OsHelperManager,
    keychain::OsKeychain,
    paths::{TargetOs, resolve_app_dir, resolve_app_dir_and_override},
    service_lock::{HELPER_LOCK_FILE, HelperLock},
    takeover::{
        self, CallerRole, CheckFinding, CheckReport, Clock, OsHelperRegistrar, OsProcessTable,
        SystemClock, TakeoverContext, TakeoverOutcome, TakeoverState,
    },
    uninstall::{LiveUninstallHooks, UninstallOptions, run_uninstall},
};
use std::path::Path;
use std::process::ExitCode;

/// This build's version, from its compile-time tag (`""` for an unstamped build).
fn app_version() -> &'static str {
    cashpilot_desktop_shell::version_from_tag(option_env!("CASHPILOT_BUILD_TAG"))
}

fn current_exe_string() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

/// The `--check` refusal for an error before the preflight runs (the folder or the
/// environment cannot be read). With `--json` it is a report like any other refusal,
/// so a caller that parses stdout always gets one; otherwise it goes to stderr.
fn check_setup_refusal(json: bool, app_dir: Option<&Path>, code: &str, err: &str) -> ExitCode {
    if json {
        let report = CheckReport {
            exit_code: 1,
            app_dir: app_dir.map(|d| d.display().to_string()).unwrap_or_default(),
            backup_needed: false,
            planned_steps: Vec::new(),
            findings: vec![CheckFinding {
                level: "refuse".to_owned(),
                code: code.to_owned(),
                message: err.to_owned(),
            }],
        };
        if let Ok(out) = serde_json::to_string_pretty(&report) {
            println!("{out}");
        }
    } else {
        eprintln!("CashPilotClub Desktop: {err}");
    }
    ExitCode::from(1)
}

fn run_check_cmd(json: bool, data_dir: Option<&Path>) -> ExitCode {
    let (app_dir, custom_data_dir) = match resolve_app_dir_and_override(data_dir) {
        Ok(res) => res,
        Err(err) => return check_setup_refusal(json, None, "invalid_data_dir", &err),
    };
    let env = match cashpilot_desktop_runtime::config::current_env_map_for_cli(data_dir) {
        Ok(env) => env,
        Err(err) => return check_setup_refusal(json, Some(&app_dir), "invalid_environment", &err),
    };
    let exe = current_exe_string();
    let procs = OsProcessTable::new();
    let own_start_time_ms = match procs.current_start_time_ms() {
        Ok(ms) => ms,
        Err(err) => return check_setup_refusal(json, Some(&app_dir), "old_helper_alive", &err),
    };
    let registrar = OsHelperRegistrar::new(&app_dir);
    let report = takeover::run_check(&TakeoverContext::new(
        CallerRole::Window,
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
        &SystemClock,
    ));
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
/// - Works on a folder only while no other helper does ([`HelperLock`]), and holds that turn until
///   it ends. A second helper changes nothing and tries again with the same pauses.
/// - Never stops its own OS service job, never launches a window, never writes `helper-version`;
///   it records itself in `helper-run.json` instead.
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
    // Record who this helper is before anything else, so a later version can read which
    // program works on the folder. A failure is logged only. A folder that this version may not
    // write in gets the record once it is repaired.
    let recorded = std::cell::Cell::new(false);
    let record = || {
        if recorded.get() || folder::check_data_folder(&app_dir).is_err() {
            return;
        }
        // A full disk can keep the record out now. Each try makes room first, so the next
        // one writes it.
        match cashpilot_desktop_shell::helper::this_process_record(app_version()).and_then(|rec| {
            cashpilot_desktop_shell::helper::write_helper_run_record(&app_dir, &rec)
        }) {
            Ok(()) => recorded.set(true),
            Err(err) => eprintln!("background helper: {err}"),
        }
    };
    let exe = current_exe_string();
    let registrar = OsHelperRegistrar::new(&app_dir);
    let clock = SystemClock;
    let last_try = std::cell::Cell::new(0);
    // Held until the process ends.
    let mut turn = None;

    let _ = takeover::run_daemon_with_backoff(
        |published_last_time| {
            last_try.set(clock.now_ms());
            let attempt = || {
                // A new one for each try, with new time for second looks.
                let procs = OsProcessTable::new();
                let own_start_time_ms = procs.current_start_time_ms()?;
                let mut ctx = TakeoverContext::new(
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
                ctx.published_last_time = published_last_time;
                takeover::run(&ctx)
            };
            run_daemon_attempt(
                || in_helper_turn(&app_dir, &mut turn, &record, attempt),
                |msg| eprintln!("{msg}"),
            )
        },
        || takeover::is_done_since(&app_dir, last_try.get()),
        std::thread::sleep,
        None,
    );

    run_background_workload()
}

/// Run one takeover as the one helper of the folder. It is done only for a helper that has its
/// turn: a folder that was refused at first can be repaired while the takeover begins. `record`
/// notes who the helper is, also when the takeover is refused then. One without its turn would
/// write over the record of the helper that has it.
fn in_helper_turn(
    app_dir: &Path,
    turn: &mut Option<HelperLock>,
    record: &dyn Fn(),
    takeover: impl FnOnce() -> Result<TakeoverOutcome, String>,
) -> Result<TakeoverOutcome, String> {
    take_helper_turn(app_dir, turn)?;
    if turn.is_some() {
        record();
    }
    let out = takeover()?;
    if out.state == TakeoverState::Done {
        take_helper_turn(app_dir, turn)?;
        if turn.is_none() {
            return Err("the data folder is refused again".to_owned());
        }
        record();
    }
    Ok(out)
}

/// Become the one helper of the folder, unless this process is it already. A folder that this
/// version may not write in gets no lock: the takeover refuses it with the reason.
fn take_helper_turn(app_dir: &Path, turn: &mut Option<HelperLock>) -> Result<(), String> {
    if turn.is_some() || folder::check_data_folder(app_dir).is_err() {
        return Ok(());
    }
    *turn = HelperLock::try_take(app_dir).map_err(|e| {
        format!(
            "cannot lock {}: {e}",
            app_dir.join(HELPER_LOCK_FILE).display()
        )
    })?;
    if turn.is_none() {
        return Err("another background helper works on this folder".to_owned());
    }
    Ok(())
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

/// `--macvm daemon|install|remove` (Go `runMacVMMain`): the root check, flags,
/// exit codes and stderr text are Go's; off macOS it prints `--macvm runs only
/// on macOS` and exits 2.
fn run_macvm_cmd(role: &str, args: &[String]) -> ExitCode {
    let rc = cashpilot_securevm_macos::macvm_main(role, args, env!("CARGO_PKG_VERSION"));
    ExitCode::from(u8::try_from(rc).unwrap_or(1))
}

/// The refusal of a Secure VM command on Windows, one text for all of them: this version
/// has no Secure VM there. `None`: another command, or another system.
fn vm_command_refusal(
    parsed: &Result<cli::Command, &'static str>,
    on_windows: bool,
    host: &dyn VmHost,
) -> Option<String> {
    let is_vm_command = match parsed {
        Ok(cli::Command::VmGuard { .. } | cli::Command::VmEarnerPassword { .. }) => true,
        Err(mode) => cli::VM_COMMANDS.contains(mode),
        Ok(_) => false,
    };
    (on_windows && is_vm_command).then(|| old_vm::command_refusal(host))
}

/// The folder startup records this process in, or `None` to record nothing: the folder
/// the command will use, only when it exists, and never for the VM role stubs. An uninstall cleanup records only in a
/// folder it may act on (`safe_data_dir`, the check that decides whether cleanup locks
/// it), so a symlinked or unsafe target is never written through. No command records in a
/// folder whose paths lead somewhere else, or in the one of a Secure VM.
fn startup_record_dir<R, E>(
    parsed: &Result<cli::Command, &'static str>,
    home: Option<&Path>,
    resolve: R,
) -> Option<std::path::PathBuf>
where
    R: Fn(Option<&Path>) -> Result<std::path::PathBuf, E>,
{
    let cmd = parsed.as_ref().ok()?;
    // The VM role stubs exit at once and never use a Desktop folder, and the process
    // scan already tells them from a window by their arguments, so they write nothing.
    if matches!(
        cmd,
        cli::Command::MacVm { .. }
            | cli::Command::VmGuard { .. }
            | cli::Command::VmEarnerPassword { .. }
    ) {
        return None;
    }
    let app_dir = resolve(cmd.data_dir()).ok()?;
    if !app_dir.exists() || folder::check_data_folder(&app_dir).is_err() {
        return None;
    }
    if matches!(cmd, cli::Command::UninstallCleanup { .. })
        && cashpilot_desktop_runtime::paths::safe_data_dir(&app_dir, home).is_err()
    {
        return None;
    }
    Some(app_dir)
}

fn main() -> ExitCode {
    // Parse CLI arguments once so startup process registration and command dispatch
    // always resolve the exact same `--data-dir` / `-data-dir` directory.
    let parsed = cli::command(std::env::args_os().skip(1));

    if let Some(refusal) = vm_command_refusal(&parsed, cfg!(windows), &OsVmHost) {
        eprintln!("CashPilotClub Desktop: {refusal}");
        return ExitCode::from(2);
    }

    // Finding 3: Record this 3.0 process into `.takeover.run/3x-processes.json` as the
    // very first step of `main()` for every mode that uses a Desktop folder (window,
    // daemon, --check, --uninstall-cleanup, headless/disposable, and single-instance
    // second process) so a concurrent takeover scan can never mistake us for a 2.x
    // helper. `--check` must be recorded too: Go 2.x has no such flag, so the scan
    // reads its arguments as a window's. The `--macvm` and `--vm-guard` stubs record
    // nothing (`startup_record_dir`).
    //
    // A rejected command records nothing: it exits 2 below without touching any folder.
    if let Ok(cmd) = &parsed
        && let Some(app_dir) = startup_record_dir(
            &parsed,
            cashpilot_desktop_runtime::uninstall::user_home_dir().as_deref(),
            resolve_app_dir,
        )
        && let Err(err) = takeover::enter_folder(
            &app_dir,
            !matches!(cmd, cli::Command::Window(_) | cli::Command::Daemon { .. }),
        )
    {
        eprintln!(
            "CashPilotClub Desktop: could not record this process in {}: {err}",
            app_dir.display()
        );
        // A window or daemon that another process keeps out of the list must not run
        // unrecorded: a takeover scanning now would take it for a 2.x helper. Other
        // recorder errors also fail the takeover's own record step, which refuses
        // visibly. `--check` reads only, and `--uninstall-cleanup` holds the folder's
        // takeover lock while it acts, so both go on.
        if takeover::is_record_lock_timeout(&err)
            && matches!(cmd, cli::Command::Window(_) | cli::Command::Daemon { .. })
        {
            return ExitCode::FAILURE;
        }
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
        Ok(cli::Command::VmGuard { .. }) => {
            eprintln!("vm-guard: Windows Secure VM guard is only supported on Windows");
            return ExitCode::from(2);
        }
        Ok(cli::Command::VmEarnerPassword { bad_args }) => {
            let rc = cashpilot_securevm_windows::vm_earner_password_product(bad_args);
            return ExitCode::from(u8::try_from(rc).unwrap_or(1));
        }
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
        eprintln!("CashPilotClub Desktop requires the gui feature and the built screens");
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CodeRabbit #1434 main.rs:256/260: a rejected command has no folder to record in
    /// (it never reaches `startup_record_dir`), and an uninstall cleanup never records
    /// through a symlinked folder, while other modes and safe folders still record.
    #[cfg(unix)]
    #[test]
    fn r15_startup_records_only_in_a_folder_the_command_may_use() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let home = tmp.path().join("home");

        // The default folder exists, so only the parse error keeps a rejected command
        // from recording there.
        let default = tmp.path().join("default");
        std::fs::create_dir(&default).unwrap();
        let resolve = |dir: Option<&Path>| -> Result<std::path::PathBuf, String> {
            Ok(dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| default.clone()))
        };
        let record = |args: &[&str]| startup_record_dir(&cli::command(args), Some(&home), resolve);

        let link_s = link.to_str().unwrap();
        let real_s = real.to_str().unwrap();
        assert_eq!(
            record(&["--uninstall-cleanup", "--delete-data", "--data-dir", link_s]),
            None
        );
        assert_eq!(
            record(&["--uninstall-cleanup", "--delete-data", "--data-dir", real_s]),
            Some(real.clone())
        );
        assert_eq!(
            record(&["--check", "--data-dir", link_s]),
            Some(link.clone())
        );
        assert_eq!(
            record(&["--check", "--data-dir", home.to_str().unwrap()]),
            None,
            "a missing folder is not created"
        );
        assert_eq!(record(&["--check"]), Some(default.clone()));
        // A path in the folder that leads somewhere else, and the folder of a Secure VM.
        let bent = tmp.path().join("bent");
        std::fs::create_dir(&bent).unwrap();
        std::os::unix::fs::symlink(&real, bent.join(".takeover.run")).unwrap();
        let bent_s = bent.to_str().unwrap();
        for args in [
            &["--check", "--data-dir", bent_s][..],
            &["--daemon", "--data-dir", bent_s],
            &["--data-dir", bent_s],
            &["--uninstall-cleanup", "--data-dir", bent_s],
        ] {
            assert_eq!(record(args), None, "{args:?}");
        }
        assert_eq!(
            record(&["--data-dir", real_s, "--check=nope"]),
            None,
            "a rejected command records in no folder"
        );
    }

    /// A computer with, without, or with a hidden Secure VM.
    struct Host(Result<bool, String>);

    impl VmHost for Host {
        fn folder_exists(&self, _: &str) -> Result<bool, String> {
            self.0.clone()
        }
        fn task_exists(&self, _: &str) -> Result<bool, String> {
            self.0.clone()
        }
        fn is_file(&self, _: &str) -> Result<bool, String> {
            self.0.clone()
        }
        fn task_program(&self, _: &str) -> Result<Option<String>, String> {
            let guard = r"C:\ProgramData\CashPilot\guard\CashPilot-guard.exe";
            Ok(self.0.clone()?.then(|| guard.to_owned()))
        }
    }

    #[test]
    fn every_secure_vm_command_refuses_on_windows_with_one_text() {
        let folder = r"C:\ProgramData\CashPilot";
        let commands: [&[&str]; 17] = [
            &["--vm-setup", "params.json"],
            &["--vm-remove", folder],
            &["--vm-inspect=desired.json"],
            &["--vm-guard", folder],
            &["--vm-guard", folder, "--once", "boot"],
            &["--vm-guard", folder, "--once", "nope"],
            &["--vm-guard", folder, "--once"],
            &["--vm-guard", r"C:\Users\me"],
            &["--vm-guard="],
            &["--vm-setup", "params.json", "--daemon"],
            &["--vm-setup", "params.json", "--resume-setup=bogus"],
            &["--vm-remove", folder, "--daemon=bogus"],
            &["--vm-earner-password"],
            &["--vm-earner-password", "extra"],
            &["--vm-earner-password", "--bogus"],
            &["--vm-earner-password", "--data-dir"],
            &["--vm-earner-password=nope"],
        ];
        for (host, part) in [
            (Host(Ok(true)), "is still in place"),
            (Host(Ok(false)), "cannot manage a Secure VM on Windows"),
            (Host(Err("access denied".to_owned())), "cannot tell"),
        ] {
            let texts: std::collections::BTreeSet<_> = commands
                .iter()
                .map(|args| {
                    vm_command_refusal(&cli::command(*args), true, &host)
                        .unwrap_or_else(|| panic!("{args:?} does not refuse"))
                })
                .collect();
            assert_eq!(texts.len(), 1, "{texts:?}");
            let text = texts.first().unwrap();
            assert!(text.contains(part), "{text}");
            assert!(text.contains("nothing was changed"), "{text}");
        }
        let host = Host(Ok(true));
        assert_eq!(
            vm_command_refusal(&cli::command(["--check"]), true, &host),
            None
        );
        assert_eq!(
            vm_command_refusal(&cli::command(["--vm-setup", "x"]), false, &host),
            None
        );
        // Other systems still answer this one themselves.
        assert_eq!(
            vm_command_refusal(&cli::command(["--vm-earner-password"]), false, &host),
            None
        );
    }

    /// The second helper of a folder is refused before it writes anything, and works as soon as
    /// the first one ended. The first one keeps its turn over all its tries.
    #[test]
    fn a_folder_has_one_background_helper() {
        let tmp = tempfile::tempdir().unwrap();
        // A folder that is not there yet is no reason to work without the lock.
        let app = tmp.path().join("new");
        let (mut first, mut second) = (None, None);
        take_helper_turn(&app, &mut first).unwrap();
        take_helper_turn(&app, &mut first).unwrap();
        for _ in 0..2 {
            let why = take_helper_turn(&app, &mut second).unwrap_err();
            assert!(why.contains("another background helper"), "{why}");
            assert!(second.is_none());
        }
        let there = std::fs::read_dir(&app).unwrap();
        let there: Vec<_> = there.map(|e| e.unwrap().file_name()).collect();
        assert_eq!(there, [HELPER_LOCK_FILE], "no data folder, no record");
        // Another folder is free.
        take_helper_turn(&tmp.path().join("other"), &mut None).unwrap();
        drop(first);
        take_helper_turn(&app, &mut second).unwrap();
        assert!(second.is_some());
    }

    /// In a folder with a link in it nothing is written. The takeover says why.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_leads_somewhere_else_gets_no_lock() {
        let tmp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("nowhere", tmp.path().join("data")).unwrap();
        let mut turn = None;
        take_helper_turn(tmp.path(), &mut turn).unwrap();
        assert!(turn.is_none() && !tmp.path().join(HELPER_LOCK_FILE).exists());
    }

    /// The folder is repaired between the first look and the takeover. The helper goes on only
    /// with its turn, and not beside another one.
    #[test]
    fn a_takeover_is_done_only_with_the_turn() {
        let done = || TakeoverOutcome {
            state: TakeoverState::Done,
            reason: String::new(),
            detail: String::new(),
            registration: takeover::RegistrationStatus::Unchanged,
            migrated: false,
            stopped_pids: Vec::new(),
            undecryptable_rows: 0,
            published_copy: false,
        };
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        // A folder with a file in the place of its data is refused.
        let refused = || std::fs::write(&data, "").unwrap();
        let repaired = || {
            std::fs::remove_file(&data).unwrap();
            Ok(done())
        };
        let (mut one, mut two) = (None, None);
        let written = std::cell::Cell::new(0);
        let record = || written.set(written.get() + 1);
        refused();
        let early = || {
            assert_eq!(written.get(), 0, "a record without the turn");
            repaired()
        };
        in_helper_turn(tmp.path(), &mut one, &record, early).unwrap();
        assert!(one.is_some());
        assert_eq!(written.get(), 1);
        // With its turn it writes before the takeover, which can be refused.
        let late = || {
            assert_eq!(written.get(), 2);
            Err("refused".to_owned())
        };
        in_helper_turn(tmp.path(), &mut one, &record, late).unwrap_err();
        // Now `one` has it, and only the takeover of `two` sees the folder without a fault.
        refused();
        let why = in_helper_turn(tmp.path(), &mut two, &record, repaired).unwrap_err();
        assert!(why.contains("another background helper"), "{why}");
        refused();
        let why = in_helper_turn(tmp.path(), &mut two, &record, || Ok(done())).unwrap_err();
        assert!(why.contains("refused again") && two.is_none(), "{why}");
        assert_eq!(
            written.get(),
            2,
            "a record over the one of the first helper"
        );
    }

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
