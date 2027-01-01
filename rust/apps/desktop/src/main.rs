// Headless builds need a console for Ctrl-C, including combined builds.
#![cfg_attr(
    all(windows, feature = "gui", not(feature = "headless")),
    windows_subsystem = "windows"
)]

#[cfg(feature = "gui")]
mod activity;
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
mod helper;
#[cfg(feature = "gui")]
mod money;
#[cfg(feature = "gui")]
mod secure_vm;
#[cfg(feature = "gui")]
mod services;
#[cfg(feature = "gui")]
mod shell;
#[cfg(feature = "gui")]
mod system;
#[cfg(any(feature = "gui", test))]
mod tray;
#[cfg(feature = "gui")]
mod usage;

use cashpilot_desktop_native::native::{NATIVE_GATE_FLAG, run_native_gate};
use cashpilot_desktop_runtime::{
    handover::{
        folder, guard,
        old_vm::{self, OsVmHost, VmHost},
        texts,
    },
    helper::OsHelperManager,
    keychain::OsKeychain,
    paths::{TargetOs, resolve_app_dir, resolve_app_dir_and_override},
    takeover::{
        self, CallerRole, CheckFinding, CheckReport, Clock, OsHelperRegistrar, OsProcessTable,
        SystemClock, TakeoverContext, TakeoverOutcome, TakeoverState,
    },
    turn::{HELPER_LOCK_FILE, HelperLock, WorkTurn},
    uninstall::{EXIT_IN_USE, LiveUninstallHooks, UninstallOptions, run_uninstall},
};
#[cfg(feature = "gui")]
use helper::Worker;
use std::path::Path;
use std::process::ExitCode;

/// This build's version, from its compile-time tag (`""` for an unstamped build).
fn app_version() -> &'static str {
    let tag = option_env!("CASHPILOT_BUILD_TAG");
    // Without one, a test could not see that a report has no version.
    #[cfg(test)]
    let tag = tag.or(Some("v0.0.1-test"));
    cashpilot_desktop_shell::version_from_tag(tag)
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

/// The exit code of `--check --upgrade` when the earlier version has to stay. Only 0 says that it
/// may be replaced; the setup takes every other end, a crash too, as "no".
const KEEP_THE_EARLIER_VERSION: u8 = 3;

/// Write `text` as the Windows setup reads it. It is one line, because the setup reads one. The
/// setup skips the mark at the start. Without a text there is no file, and the setup shows nothing.
fn write_answer(file: &Path, text: &str) -> std::io::Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let line = text.replace(['\r', '\n'], " ");
    let bytes: Vec<u8> = std::iter::once(0xFEFF)
        .chain(line.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(file, bytes)
}

/// The languages of the user's account, for a text that the setup shows.
fn system_languages() -> Vec<String> {
    #[cfg(feature = "gui")]
    return sys_locale::get_locales().collect();
    #[cfg(not(feature = "gui"))]
    Vec::new()
}

/// `--check --upgrade`: may this version replace the earlier one? It writes nothing but `answer`.
fn run_upgrade_check(json: bool, answer: Option<&Path>, data_dir: Option<&Path>) -> ExitCode {
    let app_dir = match resolve_app_dir(data_dir) {
        Ok(dir) => dir,
        Err(err) => return check_setup_refusal(json, None, "invalid_data_dir", &err),
    };
    if answer.is_some() {
        texts::use_language_of(&app_dir, &system_languages());
    }
    let env = match cashpilot_desktop_runtime::config::current_env_map_for_cli(data_dir) {
        Ok(env) => env,
        Err(err) => return check_setup_refusal(json, Some(&app_dir), "invalid_environment", &err),
    };
    let registrar = OsHelperRegistrar::new(&app_dir);
    // Who may go on reads first what this version does not have yet.
    let (refusal, text) = match guard::check_upgrade(&app_dir, &env, &registrar, &OsVmHost) {
        Ok(earlier) => (None, earlier.then(texts::what_comes_back_later)),
        Err(stop) => {
            let text = guard::message(&stop);
            (Some(stop), Some(text))
        }
    };
    if let Some(file) = answer
        && let Err(err) = write_answer(file, text.as_deref().unwrap_or_default())
    {
        eprintln!("CashPilotClub Desktop: {}: {err}", file.display());
        return ExitCode::FAILURE;
    }
    let exit_code = if refusal.is_some() {
        KEEP_THE_EARLIER_VERSION
    } else {
        0
    };
    if json {
        let report = CheckReport {
            exit_code,
            app_dir: app_dir.display().to_string(),
            backup_needed: false,
            planned_steps: Vec::new(),
            findings: text
                .into_iter()
                .map(|message| CheckFinding {
                    level: if refusal.is_some() { "refuse" } else { "info" }.to_owned(),
                    code: refusal
                        .as_ref()
                        .map_or("comes_back_later", |stop| stop.reason)
                        .to_owned(),
                    message,
                })
                .collect(),
        };
        if let Ok(out) = serde_json::to_string_pretty(&report) {
            println!("{out}");
        }
    } else if let Some(text) = text {
        println!("{text}");
    }
    ExitCode::from(exit_code)
}

/// `--daemon` (`C1B-SPEC.md`, Finding 5):
/// - Runs `takeover::run(ctx)` at start under `.takeover.lock`.
/// - Works on a folder only while no other helper does ([`HelperLock`]), and holds that turn until
///   it ends. A second helper changes nothing and tries again with the same pauses.
/// - Never stops its own OS service job, never launches a window, never writes `helper-version`;
///   it records itself in `helper-run.json` instead.
/// - On refusal, idles with exponential backoff (30s -> 60s -> 120s -> 300s cap) rather than
///   exiting with FAILURE into a launchd KeepAlive / systemd Restart=always storm.
/// - Runs the app only while no window has the folder. It gives way to a window, and begins again
///   with a new look at the folder when the window is gone.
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
        if recorded.get() || stays_as_it_is(&app_dir) {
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
    let worker = match Worker::new(&app_dir) {
        Ok(worker) => worker,
        Err(err) => {
            eprintln!("CashPilotClub Desktop: cannot listen for the stop of the system: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut failed_starts = 0;
    let said = std::cell::RefCell::new(Said::default());

    loop {
        let mut work = None;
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
                    || {
                        in_helper_turn(&app_dir, &mut turn, &record, |lock| {
                            in_work_turn(
                                &mut work,
                                lock,
                                |lock| worker.turn(&app_dir, lock),
                                attempt,
                            )
                        })
                    },
                    |msg| said.borrow_mut().say(msg),
                )
            },
            || takeover::is_done_since(&app_dir, last_try.get()),
            |long| worker.pause(long),
            None,
        );
        let Some(work) = work else { continue };
        match worker.work(&app_dir, work) {
            Ok(()) => failed_starts = 0,
            Err(err) => {
                said.borrow_mut().say(&format!(
                    "CashPilotClub Desktop could not start in the background: {err}"
                ));
                let pauses = cashpilot_desktop_runtime::handover::flow::DAEMON_REFUSAL_BACKOFF_SECS;
                let pause = pauses[failed_starts.min(pauses.len() - 1)];
                failed_starts += 1;
                worker.pause(std::time::Duration::from_secs(pause));
            }
        }
    }
}

/// A helper that is refused tries again every few minutes, for as long as the reason lasts. Its log
/// gets the same reason once a day.
#[derive(Default)]
struct Said(Option<(String, std::time::Instant)>);

impl Said {
    fn say(&mut self, text: &str) {
        if self.is_new(text, std::time::Instant::now()) {
            eprintln!("{text}");
        }
    }

    fn is_new(&mut self, text: &str, now: std::time::Instant) -> bool {
        const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
        if matches!(&self.0, Some((last, at)) if last == text && now.duration_since(*at) < DAY) {
            return false;
        }
        self.0 = Some((text.to_owned(), now));
        true
    }
}

/// The takeover is done, but this process has no turn: the folder was refused a moment before.
const REPAIRED_MEANWHILE: &str = "the data folder was repaired meanwhile";

/// Run one takeover as the one process that may work on the folder, and keep that turn in `work`
/// when it is done. While a window has the folder, this waits. Without `lock` the folder was
/// refused, and nothing is locked in it.
fn in_work_turn(
    work: &mut Option<WorkTurn>,
    lock: Option<&HelperLock>,
    wait: impl FnOnce(&HelperLock) -> std::io::Result<WorkTurn>,
    takeover: impl FnOnce() -> Result<TakeoverOutcome, String>,
) -> Result<TakeoverOutcome, String> {
    let turn = match lock.map(wait).transpose() {
        Ok(turn) => turn,
        Err(err) => return Err(format!("cannot tell whether a window works: {err}")),
    };
    let out = takeover()?;
    if out.state == TakeoverState::Done {
        if turn.is_none() {
            return Err(REPAIRED_MEANWHILE.to_owned());
        }
        *work = turn;
    }
    Ok(out)
}

/// Run one takeover as the one helper of the folder. It is done only for a helper that has its
/// turn: a folder that was refused at first can be repaired while the takeover begins. `record`
/// notes who the helper is, also when the takeover is refused then. One without its turn would
/// write over the record of the helper that has it.
fn in_helper_turn(
    app_dir: &Path,
    turn: &mut Option<HelperLock>,
    record: &dyn Fn(),
    takeover: impl FnOnce(Option<&HelperLock>) -> Result<TakeoverOutcome, String>,
) -> Result<TakeoverOutcome, String> {
    take_helper_turn(app_dir, turn)?;
    if turn.is_some() {
        record();
    }
    let out = takeover(turn.as_ref())?;
    if out.state == TakeoverState::Done {
        take_helper_turn(app_dir, turn)?;
        if turn.is_none() {
            return Err("the data folder is refused again".to_owned());
        }
        record();
    }
    Ok(out)
}

/// Whether this version may not write in the folder: the start would refuse it. The takeover says
/// why.
fn stays_as_it_is(app_dir: &Path) -> bool {
    guard::check(app_dir, &OsVmHost).is_err()
}

/// Become the one helper of the folder, unless this process is it already. A folder that this
/// version may not write in gets no lock: the takeover refuses it with the reason.
fn take_helper_turn(app_dir: &Path, turn: &mut Option<HelperLock>) -> Result<(), String> {
    if turn.is_some() || stays_as_it_is(app_dir) {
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

/// Without the window there is no app to run, so this one only holds the place of the helper: a
/// service manager would start it again and again. It is not the product.
#[cfg(not(feature = "gui"))]
struct Worker;

#[cfg(not(feature = "gui"))]
impl Worker {
    fn new(_: &Path) -> std::io::Result<Self> {
        Ok(Self)
    }

    fn pause(&self, long: std::time::Duration) {
        std::thread::sleep(long);
    }

    fn turn(&self, app_dir: &Path, lock: &HelperLock) -> std::io::Result<WorkTurn> {
        WorkTurn::for_helper(app_dir, lock)?.ok_or(std::io::ErrorKind::WouldBlock.into())
    }

    fn work(&self, _: &Path, turn: WorkTurn) -> Result<(), String> {
        drop(turn);
        eprintln!("CashPilotClub Desktop daemon: this build cannot work without the window");
        loop {
            std::thread::park();
        }
    }
}

const DELETE_DATA_NOTICE: &str = "To delete the shared keychain entries, include --delete-shared-keychain in the same command as --delete-data. You cannot add it after the erase. Keep the keys if any other data folder uses them.";

fn delete_data_notice(opts: &UninstallOptions) -> Option<&'static str> {
    (opts.delete_data && !opts.delete_shared_keychain).then_some(DELETE_DATA_NOTICE)
}

fn run_uninstall_cmd(
    opts: UninstallOptions,
    answer: Option<&Path>,
    data_dir: Option<&Path>,
) -> ExitCode {
    let app_dir = match resolve_app_dir(data_dir) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("uninstall-cleanup: could not find the data folder: {err}");
            return ExitCode::FAILURE;
        }
    };
    if answer.is_some() {
        texts::use_language_of(&app_dir, &system_languages());
    }
    if let Some(notice) = delete_data_notice(&opts) {
        println!("{notice}");
    }
    let helper = OsHelperManager::new(&app_dir);
    let report = run_uninstall(&app_dir, &opts, &helper, &OsKeychain, &LiveUninstallHooks);
    for line in &report.lines {
        println!("{line}");
    }
    for fail in &report.failures {
        eprintln!("uninstall-cleanup: {fail}");
    }
    if let Some(file) = answer
        && report.exit_code == EXIT_IN_USE
        && let Err(err) = write_answer(file, &report.failures.join(" "))
    {
        // The setup has a text of its own then. The exit code is what counts.
        eprintln!("uninstall-cleanup: {}: {err}", file.display());
    }
    ExitCode::from(report.exit_code)
}

/// `--macvm daemon|install|remove` (Go `runMacVMMain`): off macOS it prints `--macvm runs
/// only on macOS` and exits 2. On macOS [`macvm_refusal`] answers first.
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

/// The refusal of every `--macvm` command on macOS, for each user and before anything else
/// happens: this version has no Secure VM there either. `None`: another command, or another
/// system.
fn macvm_refusal(
    parsed: &Result<cli::Command, &'static str>,
    on_macos: bool,
) -> Option<&'static str> {
    let is_macvm = matches!(parsed, Ok(cli::Command::MacVm { .. }) | Err("macvm"));
    (on_macos && is_macvm).then_some(
        "This version cannot manage a Secure VM on macOS, and nothing was changed. To remove one that an earlier version set up, see https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md",
    )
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
    // The setup's question writes nothing either: the earlier version may have to stay.
    if matches!(
        cmd,
        cli::Command::UninstallHelp
            | cli::Command::MacVm { .. }
            | cli::Command::VmGuard { .. }
            | cli::Command::VmEarnerPassword { .. }
            | cli::Command::Check { upgrade: true, .. }
    ) {
        return None;
    }
    let app_dir = resolve(cmd.data_dir()).ok()?;
    if !app_dir.exists() || folder::check_data_folder(&app_dir).is_err() {
        return None;
    }
    // An uninstall acts on the folder also when the earlier version stays in use there.
    if !matches!(cmd, cli::Command::UninstallCleanup { .. })
        && guard::check(&app_dir, &OsVmHost).is_err()
    {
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
    // Before anything else: this process only starts the program of a service, for another process
    // of this app. It has no window, takes no lock and notes nothing.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == NATIVE_GATE_FLAG)
    {
        std::process::exit(run_native_gate());
    }

    // Parse CLI arguments once so startup process registration and command dispatch
    // always resolve the exact same `--data-dir` / `-data-dir` directory.
    let parsed = cli::command(std::env::args_os().skip(1));

    if let Some(refusal) = vm_command_refusal(&parsed, cfg!(windows), &OsVmHost) {
        eprintln!("CashPilotClub Desktop: {refusal}");
        return ExitCode::from(2);
    }
    if let Some(refusal) = macvm_refusal(&parsed, cfg!(target_os = "macos")) {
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
            upgrade: true,
            answer,
            json,
            data_dir,
        }) => return run_upgrade_check(json, answer.as_deref(), data_dir.as_deref()),
        Ok(cli::Command::Check { json, data_dir, .. }) => {
            return run_check_cmd(json, data_dir.as_deref());
        }
        Ok(cli::Command::UninstallHelp) => {
            println!(
                "--uninstall-cleanup [--data-dir PATH] [--answer FILE] [--remove-earners] \
                 [--remove-all-desktop-containers] [--remove-account-helper] \
                 [--delete-data [--delete-shared-keychain]]"
            );
            println!("Cleanup keeps your data folder unless you pass --delete-data.");
            println!("--remove-earners removes native earners for this folder.");
            println!(
                "--remove-all-desktop-containers removes Desktop containers for every folder on this Docker engine."
            );
            println!(
                "--remove-account-helper removes the background helper even if it serves another folder."
            );
            println!("{DELETE_DATA_NOTICE}");
            return ExitCode::SUCCESS;
        }
        Ok(cli::Command::UninstallCleanup {
            remove_earners,
            delete_data,
            delete_shared_keychain,
            remove_all_desktop_containers,
            remove_account_helper,
            answer,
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
                answer.as_deref(),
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

    #[test]
    fn keychain_notice_only_precedes_a_folder_only_erase() {
        let mut opts = UninstallOptions::default();
        assert_eq!(delete_data_notice(&opts), None);
        opts.delete_data = true;
        assert_eq!(delete_data_notice(&opts), Some(DELETE_DATA_NOTICE));
        opts.delete_shared_keychain = true;
        assert_eq!(delete_data_notice(&opts), None);
    }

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

    #[test]
    fn every_macvm_command_refuses_on_macos_with_one_text() {
        let commands: [&[&str]; 7] = [
            &["--macvm", "install"],
            &["--macvm", "install", "--owner", "alice"],
            &["--macvm", "daemon"],
            &["-macvm", "daemon", "--instance", "work"],
            &["--macvm", "remove"],
            &["--macvm", "nope"],
            &["--macvm"],
        ];
        for args in commands {
            let parsed = cli::command(args);
            let text = macvm_refusal(&parsed, true).unwrap_or_else(|| panic!("{args:?}"));
            assert!(
                text.contains("cannot manage a Secure VM on macOS"),
                "{text}"
            );
            assert!(text.contains("nothing was changed"), "{text}");
            assert!(
                text.ends_with(" see https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md"),
                "{text}"
            );
            // Other systems still answer it themselves.
            assert_eq!(macvm_refusal(&parsed, false), None, "{args:?}");
        }
        for args in [&["--check"][..], &["--daemon"], &["--vm-setup", "x"]] {
            assert_eq!(macvm_refusal(&cli::command(args), true), None, "{args:?}");
        }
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
        let early = |_: Option<&HelperLock>| {
            assert_eq!(written.get(), 0, "a record without the turn");
            repaired()
        };
        in_helper_turn(tmp.path(), &mut one, &record, early).unwrap();
        assert!(one.is_some());
        assert_eq!(written.get(), 1);
        // With its turn it writes before the takeover, which can be refused.
        let late = |lock: Option<&HelperLock>| {
            assert!(lock.is_some());
            assert_eq!(written.get(), 2);
            Err("refused".to_owned())
        };
        in_helper_turn(tmp.path(), &mut one, &record, late).unwrap_err();
        // Now `one` has it, and only the takeover of `two` sees the folder without a fault.
        refused();
        let why = in_helper_turn(tmp.path(), &mut two, &record, |_| repaired()).unwrap_err();
        assert!(why.contains("another background helper"), "{why}");
        refused();
        let why = in_helper_turn(tmp.path(), &mut two, &record, |_| Ok(done())).unwrap_err();
        assert!(why.contains("refused again") && two.is_none(), "{why}");
        assert_eq!(
            written.get(),
            2,
            "a record over the one of the first helper"
        );
    }

    #[test]
    fn a_helper_says_the_same_reason_once_a_day() {
        let mut said = Said::default();
        let now = std::time::Instant::now();
        let hours = |n: u64| now + std::time::Duration::from_secs(n * 60 * 60);
        assert!(said.is_new("no room", now));
        assert!(!said.is_new("no room", hours(23)));
        assert!(said.is_new("no room", hours(24)));
        assert!(!said.is_new("no room", hours(47)));
        assert!(said.is_new("no access", hours(47)));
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
