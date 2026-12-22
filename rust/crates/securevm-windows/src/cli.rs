//! The Windows Secure VM's command-line roles: `--vm-earner-password`
//! (`vm_setup.go`) and the front of `--vm-guard` (`vm_guard.go`).

use crate::names::guard_dir;
use cashpilot_securevm_core::Ctx;
use cashpilot_securevm_core::goflag::go_quote;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
#[cfg(any(windows, test))]
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// vm_setup.go exit codes.
pub const VM_EXIT_OK: i32 = 0;
pub const VM_EXIT_FAILED: i32 = 1;
pub const VM_EXIT_USAGE: i32 = 2;
pub const VM_EXIT_PROOF_FAILED: i32 = 3;
/// `--vm-remove` ended without an error, but it did not confirm that
/// everything this install made is gone. Its report says what is left.
pub const VM_EXIT_PARTIAL: i32 = 4;
/// `--vm-remove` ended, but it could not save its report.
pub const VM_EXIT_NO_REPORT: i32 = 5;

/// hyperv.go `ErrUnsupported`.
pub const ERR_UNSUPPORTED: &str = "the Secure VM (Windows 11 Pro) needs Windows 11 with Hyper-V";

/// vm_setup.go `vmEarnerPasswordMain`. `read` is `SecureVMPasswords.Get`.
pub fn vm_earner_password_main(
    bad_args: bool,
    on_windows: bool,
    read: impl FnOnce() -> Result<(String, String), String>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    if bad_args || !on_windows {
        let _ = writeln!(
            stderr,
            "Use --vm-earner-password on Windows with no arguments."
        );
        return VM_EXIT_USAGE;
    }
    if let Err(e) = write_vm_earner_password(stdout, read) {
        let _ = writeln!(stderr, "{e}");
        return VM_EXIT_FAILED;
    }
    VM_EXIT_OK
}

/// vm_setup.go `writeVMEarnerPassword`.
pub fn write_vm_earner_password(
    out: &mut dyn Write,
    read: impl FnOnce() -> Result<(String, String), String>,
) -> Result<(), String> {
    let (_, earner) = read()?;
    if earner.is_empty() {
        return Err("no Secure VM earner password is saved in this Windows account".into());
    }
    writeln!(out, "{earner}").map_err(|e| e.to_string())
}

/// The contexts an interrupt cancels.
static INTERRUPTS: Mutex<Vec<Arc<AtomicBool>>> = Mutex::new(Vec::new());

/// Go's `signal.NotifyContext(context.Background(), os.Interrupt)` for a role:
/// Ctrl+C and Ctrl+Break cancel the context, and the role then cleans up.
pub(crate) fn interrupt_ctx() -> Ctx {
    let ctx = Ctx::background();
    INTERRUPTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(ctx.cancel_flag());
    #[cfg(windows)]
    console::listen();
    ctx
}

/// Handles one console control event. False leaves it to Windows.
#[cfg(any(windows, test))]
pub(crate) fn console_event(kind: u32) -> bool {
    // CTRL_C_EVENT and CTRL_BREAK_EVENT: what Go calls os.Interrupt.
    if kind > 1 {
        return false;
    }
    for flag in &*INTERRUPTS.lock().unwrap_or_else(|e| e.into_inner()) {
        flag.store(true, Ordering::SeqCst);
    }
    true
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod console {
    type Handler = unsafe extern "system" fn(u32) -> i32;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<Handler>, add: i32) -> i32;
    }
    // Windows calls it on its own thread, so it may take the lock.
    unsafe extern "system" fn on_event(kind: u32) -> i32 {
        i32::from(super::console_event(kind))
    }
    pub(super) fn listen() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        // The handler is a static function, valid for the whole process.
        ONCE.call_once(|| unsafe {
            SetConsoleCtrlHandler(Some(on_event), 1);
        });
    }
}

/// What one guard routine found (the fields `runVMGuard` logs).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GuardStatus {
    pub network: String,
    pub fence: String,
    pub reason: String,
}

/// `winvm.GuardDeps`' routines.
pub trait Guard {
    fn run(&mut self, ctx: &Ctx) -> Result<(), String>;
    fn boot(&mut self, ctx: &Ctx) -> GuardStatus;
    fn pass(&mut self, ctx: &Ctx) -> GuardStatus;
}

/// vm_guard.go `vmGuardMain`: a command line the guard could not read is
/// refused before anything runs.
pub fn vm_guard_main(
    dir: &str,
    once: &str,
    parse_err: Option<&str>,
    stderr: &mut dyn Write,
    run: impl FnOnce(&str, &str) -> i32,
) -> i32 {
    if let Some(e) = parse_err {
        let _ = writeln!(stderr, "vm-guard: {e}");
        return 2;
    }
    run(dir, once)
}

/// vm_guard.go `runVMGuard`. Exit codes: 0 when the routine ran (whatever it
/// found), 1 when the loop stopped on an error, 2 for a bad `--once`.
pub fn run_vm_guard(ctx: &Ctx, g: &mut dyn Guard, once: &str, logf: &dyn Fn(&str)) -> i32 {
    let st = match once {
        "" => {
            logf("guard started");
            if let Err(e) = g.run(ctx)
                && ctx.err().is_none()
            {
                logf(&format!("guard stopped: {e}"));
                return 1;
            }
            return 0;
        }
        "boot" => g.boot(ctx),
        "pass" => g.pass(ctx),
        _ => {
            logf(&format!(
                "--once takes boot or pass, not {}",
                go_quote(once)
            ));
            return 2;
        }
    };
    logf(&format!(
        "{once}: network={} fence={} reason={}",
        st.network,
        st.fence,
        go_quote(&st.reason)
    ));
    0
}

/// vm_guard.go `guardLogFile`, `maxGuardLog`.
pub const GUARD_LOG_FILE: &str = "guard.log";
pub const MAX_GUARD_LOG: u64 = 1 << 20;

/// Go's `log.LstdFlags|log.LUTC` line.
pub fn utc_log_line(now: chrono::DateTime<chrono::Utc>, msg: &str) -> String {
    let mut s = format!("{} {msg}", now.format("%Y/%m/%d %H:%M:%S"));
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// vm_guard.go `rotatingLog`: appends to `path`, moves it to `path.1` once
/// it passes `max`.
pub struct RotatingLog {
    pub path: PathBuf,
    pub max: u64,
}

impl RotatingLog {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(GUARD_LOG_FILE),
            max: MAX_GUARD_LOG,
        }
    }

    pub fn write(&self, b: &[u8]) {
        if let Ok(m) = std::fs::metadata(&self.path)
            && m.len() + b.len() as u64 > self.max
        {
            let Some(dir) = self.path.parent() else {
                return;
            };
            let Some(rel) = self.path.file_name().and_then(|n| n.to_str()) else {
                return;
            };
            if crate::artifacts::rotate_journaled_log(dir, rel).is_err() {
                return;
            }
        }
        if let Ok(mut f) = crate::artifacts::open_log(&self.path) {
            let _ = f.write_all(b);
        }
    }
}

/// vm_guard.go `runVMGuardMain`, the product entry. Off Windows it is Go's
/// refusal. On Windows it verifies the provisioned directory identity, wires
/// `default_echo` and the rotating log (echoing to stderr when `once != ""`),
/// and runs [`crate::guard::GuardEngine`].
pub fn run_vm_guard_main(dir: &str, once: &str, on_windows: bool, stderr: &mut dyn Write) -> i32 {
    if !on_windows {
        let _ = writeln!(stderr, "vm-guard: {ERR_UNSUPPORTED}");
        return 2;
    }
    // Setup and later guard runs accept what this run writes.
    if let Err(e) = crate::artifacts::own_as_administrators() {
        let _ = writeln!(stderr, "vm-guard: {e}");
        return VM_EXIT_FAILED;
    }
    let clean_dir = match guard_dir(dir) {
        Ok(d) => d,
        Err(e) => {
            let _ = writeln!(stderr, "vm-guard: {e}");
            return 2;
        }
    };
    if let Err(e) = crate::artifacts::check_created_directory(Path::new(&clean_dir)) {
        let _ = writeln!(stderr, "vm-guard: {e}");
        return 2;
    }
    let log_dir = PathBuf::from(&clean_dir);
    let echo_stderr = !once.is_empty();
    let log_for_engine = RotatingLog::new(&log_dir);
    let log_for_cli = RotatingLog::new(&log_dir);
    let logf = move |msg: &str| {
        let line = utc_log_line(chrono::Utc::now(), msg);
        log_for_cli.write(line.as_bytes());
        if echo_stderr {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    };
    let mut engine =
        crate::guard::GuardEngine::new(crate::host::WinHost::new(&clean_dir), &clean_dir);
    engine.echo = Some(Box::new(crate::host::default_echo));
    engine.logf = Some(Box::new(move |msg: &str| {
        let line = utc_log_line(chrono::Utc::now(), msg);
        log_for_engine.write(line.as_bytes());
        if echo_stderr {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }));
    let ctx = interrupt_ctx();
    run_vm_guard(&ctx, &mut engine, once, &logf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn earner_password_like_go() {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let ok = || Ok((String::from("a"), format!("{}-x", "earner")));
        assert_eq!(vm_earner_password_main(true, true, ok, &mut o, &mut e), 2);
        assert_eq!(
            String::from_utf8_lossy(&e),
            "Use --vm-earner-password on Windows with no arguments.\n"
        );
        let (mut o, mut e) = (Vec::new(), Vec::new());
        assert_eq!(vm_earner_password_main(false, false, ok, &mut o, &mut e), 2);
        let (mut o, mut e) = (Vec::new(), Vec::new());
        assert_eq!(vm_earner_password_main(false, true, ok, &mut o, &mut e), 0);
        assert_eq!(String::from_utf8_lossy(&o), "earner-x\n");
        assert!(e.is_empty());
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let none = || Ok((String::new(), String::new()));
        assert_eq!(
            vm_earner_password_main(false, true, none, &mut o, &mut e),
            1
        );
        assert_eq!(
            String::from_utf8_lossy(&e),
            "no Secure VM earner password is saved in this Windows account\n"
        );
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let bad = || {
            Err("could not read the Secure VM's guest passwords from the keychain: x".to_owned())
        };
        assert_eq!(vm_earner_password_main(false, true, bad, &mut o, &mut e), 1);
        assert!(o.is_empty());
    }

    struct G(Result<(), String>);
    impl Guard for G {
        fn run(&mut self, _: &Ctx) -> Result<(), String> {
            self.0.clone()
        }
        fn boot(&mut self, _: &Ctx) -> GuardStatus {
            GuardStatus {
                network: "off".into(),
                fence: "unproven".into(),
                reason: "no \"plan\"".into(),
            }
        }
        fn pass(&mut self, ctx: &Ctx) -> GuardStatus {
            self.boot(ctx)
        }
    }

    /// A guard that an administrator starts by hand leaves files that the roles
    /// accept. It runs in its own process, because the owner is set for all of it.
    #[cfg(windows)]
    #[test]
    fn a_guard_started_by_hand_writes_files_the_roles_accept() {
        const DIR: &str = "CPD_TEST_GUARD_BY_HAND";
        let Some(dir) = std::env::var_os(DIR) else {
            let dir = tempfile::tempdir().unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cli::tests::a_guard_started_by_hand_writes_files_the_roles_accept",
                ])
                .env(DIR, dir.path())
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && text.contains("1 passed"), "{text}");
            return;
        };
        let accepted = |name: &str| {
            let path = Path::new(&dir).join(name);
            std::fs::write(&path, "").unwrap();
            crate::artifacts::open_file(&path, false).is_ok()
        };
        // The test process that started this one can have changed it already.
        crate::artifacts::win::own_as_user().unwrap();
        assert!(!accepted("before"));
        // It stops at the folder, before it touches the PC.
        assert_eq!(
            run_vm_guard_main("no folder", "pass", true, &mut Vec::new()),
            2
        );
        assert!(accepted("after"));
    }

    #[test]
    fn guard_routines_like_go() {
        let lines = RefCell::new(Vec::<String>::new());
        let logf = |s: &str| lines.borrow_mut().push(s.to_owned());
        let ctx = Ctx::background();
        assert_eq!(run_vm_guard(&ctx, &mut G(Ok(())), "boot", &logf), 0);
        assert_eq!(run_vm_guard(&ctx, &mut G(Ok(())), "nope", &logf), 2);
        assert_eq!(
            run_vm_guard(&ctx, &mut G(Err("hv gone".into())), "", &logf),
            1
        );
        assert_eq!(run_vm_guard(&ctx, &mut G(Ok(())), "", &logf), 0);
        let c = Ctx::background();
        c.cancel();
        assert_eq!(
            run_vm_guard(&c, &mut G(Err("canceled".into())), "", &logf),
            0
        );
        assert_eq!(
            *lines.borrow(),
            vec![
                r#"boot: network=off fence=unproven reason="no \"plan\"""#.to_owned(),
                r#"--once takes boot or pass, not "nope""#.to_owned(),
                "guard started".into(),
                "guard stopped: hv gone".into(),
                "guard started".into(),
                "guard started".into(),
            ]
        );
        let mut e = Vec::new();
        assert_eq!(
            vm_guard_main(
                "d",
                "",
                Some("flag needs an argument: -once"),
                &mut e,
                |_, _| 0
            ),
            2
        );
        assert_eq!(
            String::from_utf8_lossy(&e),
            "vm-guard: flag needs an argument: -once\n"
        );
        let mut e = Vec::new();
        assert_eq!(
            run_vm_guard_main(r"C:\ProgramData\CashPilot", "", false, &mut e),
            2
        );
        assert_eq!(
            String::from_utf8_lossy(&e),
            "vm-guard: the Secure VM (Windows 11 Pro) needs Windows 11 with Hyper-V\n"
        );
        let mut e = Vec::new();
        assert_eq!(run_vm_guard_main(r"C:\Users\me", "", true, &mut e), 2);
        assert_eq!(
            String::from_utf8_lossy(&e),
            "vm-guard: \"C:\\\\Users\\\\me\" is not the Secure VM's data folder\n"
        );
    }

    /// An interrupt ends the guard's loop and a Remove stuck in a provider.
    #[test]
    fn an_interrupt_ends_the_roles() {
        use crate::host::{FakeShell, WinHost};
        use std::time::{Duration, Instant};
        let interrupt = || {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                assert!(!console_event(2), "closing the console is not an interrupt");
                assert!(console_event(0));
            })
        };
        // Without the interrupt, the limit ends both waits and fails the test.
        let limit = Duration::from_secs(10);
        let dir = crate::artifacts::test_dir();
        let ctx = interrupt_ctx();
        let start = Instant::now();
        let sent = interrupt();
        let mut guard =
            crate::guard::GuardEngine::new(WinHost::new(dir.path().to_str().unwrap()), dir.path());
        let rc = run_vm_guard(&ctx.with_timeout(limit), &mut guard, "", &|_| {});
        sent.join().unwrap();
        assert_eq!(rc, 0);
        assert!(ctx.err().is_some() && start.elapsed() < limit);

        let ctx = interrupt_ctx();
        assert!(ctx.err().is_none(), "a new role starts live");
        let mut stuck = WinHost::new(dir.path().to_str().unwrap());
        stuck.fake = Some(FakeShell(Arc::new(|ctx, _, _, _| {
            loop {
                if let Some(e) = ctx.err() {
                    return Err(e.to_string());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })));
        let start = Instant::now();
        let sent = interrupt();
        let mut out = Vec::new();
        let rc = crate::inspect::run_vm_remove(
            &ctx.with_timeout(limit),
            r"C:\ProgramData\CashPilot",
            |_| crate::build::RemoveDeps::new(stuck, dir.path()),
            &mut out,
        );
        sent.join().unwrap();
        assert_eq!(rc, VM_EXIT_FAILED);
        assert!(String::from_utf8_lossy(&out).contains("canceled"));
        assert!(start.elapsed() < limit);
    }

    #[test]
    fn rotating_log_keeps_one_old_copy() {
        let d = crate::artifacts::test_dir();
        let l = RotatingLog {
            path: d.path().join(GUARD_LOG_FILE),
            max: 10,
        };
        l.write(b"12345678\n");
        l.write(b"abc\n");
        assert_eq!(
            std::fs::read(d.path().join("guard.log.1")).unwrap(),
            b"12345678\n"
        );
        assert_eq!(std::fs::read(d.path().join("guard.log")).unwrap(), b"abc\n");
        assert_eq!(
            utc_log_line(
                chrono::DateTime::from_timestamp(0, 0).unwrap(),
                "guard started"
            ),
            "1970/01/01 00:00:00 guard started\n"
        );
    }
}
