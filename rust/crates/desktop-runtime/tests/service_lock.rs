//! The service lock between real processes. The second process is this test binary,
//! started again as [`peer`]. It answers one line for each command, so no test guesses
//! with a sleep what the other process has done.

use cashpilot_desktop_runtime::crypto::NativeRegistryEntry;
use cashpilot_desktop_runtime::fault::set_hook;
use cashpilot_desktop_runtime::helper::{
    HELPER_RUN_RECORD, HelperManager, HelperStatus, RunningHelper,
};
use cashpilot_desktop_runtime::keychain::{KeychainBackend, KeychainError, Secret};
use cashpilot_desktop_runtime::native_registry::{self, RegistryError};
use cashpilot_desktop_runtime::process_probe::{PidLiveness, current_start_time_ms};
use cashpilot_desktop_runtime::service_lock::{LockError, ServiceLock, ServiceLocks};
use cashpilot_desktop_runtime::turn::{HELPER_LOCK_FILE, HelperLock, WorkTurn, window_is_there};
use cashpilot_desktop_runtime::uninstall::{
    EXIT_IN_USE, EXIT_REPLACED, FirewallRemoval, LiveUninstallHooks, NativeRemovalSummary,
    ProcessProbe, UninstallHooks, UninstallOptions, UninstallReport,
    remove_native_earners_with_hooks, run_uninstall,
};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PEER: &str = "CASHPILOT_LOCK_PEER";
/// Longer than any wait that works, so only a wait that never ends reaches it.
const LONG: Duration = Duration::from_secs(20);

struct Peer {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Peer {
    fn start(app_dir: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "peer", "--nocapture"])
            .env(PEER, app_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }

    fn send(&mut self, command: &str) {
        writeln!(self.input, "{command}").unwrap();
    }

    fn answer(&mut self) -> String {
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(
                self.output.read_line(&mut line).unwrap(),
                0,
                "the other process ended"
            );
            if let Some(answer) = line.trim_end().strip_prefix("@@") {
                return answer.to_owned();
            }
        }
    }

    fn ask(&mut self, command: &str) -> String {
        self.send(command);
        self.answer()
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The second process. Does nothing in a normal test run.
#[test]
fn peer() {
    let Some(app_dir) = std::env::var_os(PEER) else {
        return;
    };
    let locks = ServiceLocks::new(Path::new(&app_dir));
    let mut held: BTreeMap<String, ServiceLock> = BTreeMap::new();
    let mut other = None;
    let mut child = None;
    let (mut window, mut helper) = (None, None);
    let say = |result: Result<(), LockError>| match result {
        Ok(()) => "ok",
        Err(LockError::Busy { .. }) => "busy",
        Err(LockError::TimeOver { .. }) => "time over",
        Err(LockError::Cancelled { .. }) => "cancelled",
        Err(LockError::Failed { .. }) => "failed",
    };
    for line in std::io::stdin().lines() {
        let line = line.unwrap();
        let words: Vec<&str> = line.split(' ').collect();
        let answer = match words[..] {
            ["try", slug] => say(locks.try_lock(slug).map(|lock| {
                held.insert(slug.to_owned(), lock);
            })),
            // Answers once someone waits for a lock this process holds.
            ["waited-for", slug] => {
                until(|| held[slug].someone_waits());
                "ok"
            }
            ["unlock", slug] => {
                drop(held.remove(slug).unwrap());
                "ok"
            }
            // Take two services together, `rounds` times.
            ["both", first, second, rounds] => {
                let mut result = Ok(());
                for _ in 0..rounds.parse().unwrap() {
                    result = locks.lock_all(&[first, second], LONG, &|| false).map(drop);
                    if result.is_err() {
                        break;
                    }
                }
                say(result)
            }
            // Start a process that inherits the lock file, and keep it running.
            ["child"] => {
                inherit_open_files();
                child = Some(Peer::start(Path::new(&app_dir)));
                "ok"
            }
            ["child-try", slug] => {
                let answer = child.as_mut().unwrap().ask(&format!("try {slug}"));
                if answer == "ok" { "ok" } else { "busy" }
            }
            // The lock with the plain system call, on a file named by hand.
            ["system-try", file] => {
                let file = File::options()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(Path::new(&app_dir).join("data").join("locks").join(file))
                    .unwrap();
                if system_try_lock(&file) {
                    other = Some(file);
                    "ok"
                } else {
                    "busy"
                }
            }
            ["system-unlock"] => {
                drop(other.take().unwrap());
                "ok"
            }
            // Write one entry of the native list for each of `count` services of one name.
            ["add", name, count] => {
                for n in 0..count.parse().unwrap() {
                    add_entry(&locks.try_lock(&format!("{name}{n}")).unwrap());
                }
                "ok"
            }
            // The entry of a service this process holds.
            ["add-held", slug] => {
                add_entry(&held[slug]);
                "ok"
            }
            // CashPilot is open here, or its helper runs.
            ["open"] => {
                match WorkTurn::for_window(Path::new(&app_dir), Duration::ZERO, &|| false) {
                    Ok(turn) => {
                        window = Some(turn);
                        "ok"
                    }
                    Err(_) => "busy",
                }
            }
            // Only the lock of the work is held, so that somebody can wait for it for long.
            ["work"] => {
                let helper = HelperLock::try_take(Path::new(&app_dir)).unwrap().unwrap();
                window = WorkTurn::for_helper(Path::new(&app_dir), &helper).unwrap();
                "ok"
            }
            ["close"] => {
                drop(window.take());
                "ok"
            }
            ["help"] => {
                helper = HelperLock::try_take(Path::new(&app_dir)).unwrap();
                note_this_process(Path::new(&app_dir));
                if helper.is_some() { "ok" } else { "busy" }
            }
            ["stop-help"] => {
                drop(helper.take());
                "ok"
            }
            // A helper that works, and whose process ends when it has to give way.
            ["work-until-a-window"] => {
                let dir = PathBuf::from(&app_dir);
                let helper = HelperLock::try_take(&dir).unwrap().unwrap();
                note_this_process(&dir);
                let work = WorkTurn::for_helper(&dir, &helper).unwrap().unwrap();
                std::thread::spawn(move || {
                    while !window_is_there(&dir).unwrap() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    // A step did not end in time. Who waits for the work finds no helper then.
                    drop(helper);
                    let _work = work;
                    std::process::exit(1);
                });
                "ok"
            }
            // The real cleanup of native earners, with the output it has in the app.
            ["uninstall"] => {
                match remove_native_earners_with_hooks(Path::new(&app_dir), &LiveUninstallHooks) {
                    Ok(_) => "ok",
                    Err(_) => "failed",
                }
            }
            _ => panic!("unknown command {line:?}"),
        };
        // The test harness writes to the same line, so begin a new one.
        println!("\n@@{answer}");
    }
    // Nobody reads the summary of the test harness any more.
    std::process::exit(0);
}

/// As the helper does once it has its lock.
fn note_this_process(app_dir: &Path) {
    let note = serde_json::json!({
        "version": "4.0.0",
        "exe": std::env::current_exe().unwrap(),
        "pid": std::process::id(),
        "started": current_start_time_ms().unwrap(),
    });
    fs::write(app_dir.join(HELPER_RUN_RECORD), note.to_string()).unwrap();
}

fn add_entry(held: &ServiceLock) {
    until(|| {
        let result = native_registry::update_entry(held, |entry| {
            *entry = Some(NativeRegistryEntry {
                slug: held.slug().to_owned(),
                pid: 9999,
                ..Default::default()
            });
        });
        match result {
            Ok(()) => true,
            Err(RegistryError::Lock(LockError::Busy { .. })) => false,
            Err(e) => panic!("{e}"),
        }
    });
}

fn until(mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < LONG, "nothing happened in {LONG:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `flock` on the file, the call every other program on this lock makes.
#[cfg(unix)]
fn system_try_lock(file: &File) -> bool {
    use std::os::fd::AsRawFd;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return true;
    }
    let error = std::io::Error::last_os_error();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock, "{error}");
    false
}

/// `LockFileEx` on the first byte only, the call every other program on this lock makes.
#[cfg(windows)]
fn system_try_lock(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
    };
    let mut overlapped = unsafe { std::mem::zeroed() };
    let flags = LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY;
    if unsafe { LockFileEx(file.as_raw_handle() as _, flags, 0, 1, 0, &mut overlapped) } != 0 {
        return true;
    }
    let error = std::io::Error::last_os_error();
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_LOCK_VIOLATION as i32),
        "{error}"
    );
    false
}

/// Let the next child process inherit every regular file this process has open.
#[cfg(unix)]
fn inherit_open_files() {
    let mut files = 0;
    for fd in 3..256 {
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut stat) } == 0
            && stat.st_mode & libc::S_IFMT == libc::S_IFREG
        {
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, 0);
            files += 1;
        }
    }
    assert!(files > 0, "the lock file is not open");
}

#[cfg(windows)]
fn inherit_open_files() {
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_DISK, GetFileType};
    let mut files = 0;
    for value in (4..4096usize).step_by(4) {
        let handle = value as windows_sys::Win32::Foundation::HANDLE;
        if unsafe { GetFileType(handle) } == FILE_TYPE_DISK
            && unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) }
                != 0
        {
            files += 1;
        }
    }
    assert!(files > 0, "the lock file is not open");
}

fn in_background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (done, result) = channel();
    std::thread::spawn(move || done.send(work()));
    result
}

fn lock_in_background(
    locks: &ServiceLocks,
    slug: &'static str,
) -> Receiver<Result<ServiceLock, LockError>> {
    let locks = locks.clone();
    in_background(move || locks.lock(slug, LONG, &|| false))
}

fn setup() -> (tempfile::TempDir, ServiceLocks) {
    let dir = tempfile::tempdir().unwrap();
    let locks = ServiceLocks::new(dir.path());
    (dir, locks)
}

fn is_busy<T>(result: &Result<T, LockError>) -> bool {
    matches!(result, Err(LockError::Busy { .. }))
}

#[test]
fn another_process_excludes_us_until_it_lets_go() {
    let (dir, locks) = setup();
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("try demo"), "ok");
    assert!(
        is_busy(&locks.try_lock("demo")),
        "two processes hold one service"
    );
    drop(locks.try_lock("elsewhere").unwrap());

    let waiting = lock_in_background(&locks, "demo");
    assert_eq!(other.ask("waited-for demo"), "ok");
    assert!(waiting.try_recv().is_err(), "the wait ended too early");
    assert_eq!(other.ask("unlock demo"), "ok");
    let ours = waiting.recv_timeout(LONG).unwrap().unwrap();
    assert_eq!(other.ask("try demo"), "busy");
    assert!(!ours.someone_waits(), "the ended wait still shows");
    drop(ours);
    assert_eq!(other.ask("try demo"), "ok");
}

#[test]
fn one_process_excludes_itself() {
    let (dir, locks) = setup();
    let held = locks.try_lock("demo").unwrap();
    assert!(is_busy(&locks.clone().try_lock("demo")));
    assert!(is_busy(&ServiceLocks::new(dir.path()).try_lock("demo")));
    assert!(!held.someone_waits());
    let waiting = lock_in_background(&locks, "demo");
    until(|| held.someone_waits());
    drop(held);
    drop(waiting.recv_timeout(LONG).unwrap().unwrap());
    drop(locks.try_lock("demo").unwrap());
}

/// A caller that polls by itself: the mark is there as long as the wait and no longer.
#[test]
fn a_wait_shows_until_it_gets_the_lock() {
    let (_dir, locks) = setup();
    let held = locks.try_lock("demo").unwrap();
    let mut waiter = locks.waiter("demo");
    assert!(waiter.poll().unwrap().is_none());
    assert!(held.someone_waits());
    drop(held);
    let held = waiter.poll().unwrap().unwrap();
    assert!(!held.someone_waits(), "the ended wait still shows");

    let mut given_up = locks.waiter("demo");
    assert!(given_up.poll().unwrap().is_none());
    assert!(held.someone_waits());
    drop(given_up);
    assert!(!held.someone_waits(), "the given up wait still shows");
}

/// Without its file the lock no longer reaches the other process, but it still counts here.
#[cfg(unix)]
#[test]
fn a_deleted_lock_file_does_not_let_this_process_in_twice() {
    let (_dir, locks) = setup();
    let held = locks.try_lock("demo").unwrap();
    fs::remove_file(locks.path("demo")).unwrap();
    assert!(
        is_busy(&locks.try_lock("demo")),
        "one process holds the service twice"
    );
    drop(held);
    drop(locks.try_lock("demo").unwrap());
}

#[test]
fn a_killed_holder_frees_the_service() {
    let (dir, locks) = setup();
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("try demo"), "ok");
    let waiting = lock_in_background(&locks, "demo");
    assert_eq!(other.ask("waited-for demo"), "ok");
    other.child.kill().unwrap();
    drop(waiting.recv_timeout(LONG).unwrap().unwrap());
}

#[test]
fn a_release_counts_while_a_child_has_the_file() {
    let (dir, locks) = setup();
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("try demo"), "ok");
    assert_eq!(other.ask("child"), "ok");
    assert_eq!(other.ask("child-try demo"), "busy");
    assert_eq!(other.ask("unlock demo"), "ok");
    assert!(
        locks.try_lock("demo").is_ok(),
        "the child of the last holder still blocks the service"
    );
}

#[test]
fn a_wait_ends_at_its_limit_and_on_cancel_and_holds_nothing() {
    let (dir, locks) = setup();
    let mut holder = Peer::start(dir.path());
    let mut third = Peer::start(dir.path());
    assert_eq!(holder.ask("try demo"), "ok");

    let limit = Duration::from_millis(300);
    let started = Instant::now();
    let limited = {
        let locks = locks.clone();
        in_background(move || locks.lock("demo", limit, &|| false).map(drop))
    };
    let result = limited
        .recv_timeout(LONG)
        .expect("the wait did not end at its limit");
    assert_eq!(
        result,
        Err(LockError::TimeOver {
            slug: "demo".into()
        })
    );
    assert!(started.elapsed() >= limit);

    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = {
        let (locks, cancel) = (locks.clone(), Arc::clone(&cancel));
        in_background(move || {
            locks
                .lock("demo", LONG * 10, &|| cancel.load(Ordering::SeqCst))
                .map(drop)
        })
    };
    assert_eq!(holder.ask("waited-for demo"), "ok");
    cancel.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let result = cancelled
        .recv_timeout(LONG)
        .expect("the wait did not end on cancel");
    assert_eq!(
        result,
        Err(LockError::Cancelled {
            slug: "demo".into()
        })
    );
    // One poll is 100 ms. The rest is room for a busy machine.
    assert!(started.elapsed() < Duration::from_secs(10));

    assert_eq!(holder.ask("unlock demo"), "ok");
    assert_eq!(third.ask("try demo"), "ok");
    assert_eq!(third.ask("unlock demo"), "ok");
    drop(locks.try_lock("demo").unwrap());
}

fn assert_refused(locks: &ServiceLocks, what: &str) {
    // Each result is gone before the next call, which would else wait for it.
    let check = |result: Result<ServiceLock, LockError>| {
        assert!(
            matches!(result, Err(LockError::Failed { .. })),
            "{what} was answered with {result:?}"
        );
    };
    check(locks.try_lock("demo"));
    check(locks.lock("demo", LONG, &|| false));
    check(
        locks
            .lock_all(&["demo"], LONG, &|| false)
            .map(|mut held| held.remove(0)),
    );
}

#[test]
fn a_lock_that_cannot_be_taken_refuses_the_change() {
    let (dir, locks) = setup();
    fs::write(dir.path().join("data"), b"").unwrap();
    assert_refused(&locks, "a file in place of the folder");

    let (_dir, locks) = setup();
    fs::create_dir_all(locks.path("demo")).unwrap();
    assert_refused(&locks, "a folder in place of the file");

    // Two services on one file would wait for each other.
    let (_dir, locks) = setup();
    drop(locks.try_lock("other").unwrap());
    #[cfg(unix)]
    std::os::unix::fs::symlink(locks.path("other"), locks.path("demo")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(locks.path("other"), locks.path("demo"))
        .expect("this test needs the right to make links: an administrator or developer mode");
    assert_refused(&locks, "a link");
}

#[cfg(unix)]
#[test]
fn a_file_without_rights_or_a_fifo_refuses_the_change() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let (_dir, locks) = setup();
    drop(locks.try_lock("demo").unwrap());
    // Root may open every file.
    if unsafe { libc::geteuid() } != 0 {
        fs::set_permissions(locks.path("demo"), fs::Permissions::from_mode(0o000)).unwrap();
        assert_refused(&locks, "a file without rights");
    }

    fs::remove_file(locks.path("demo")).unwrap();
    let fifo = std::ffi::CString::new(locks.path("demo").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let result = in_background(move || locks.try_lock("demo"))
        .recv_timeout(LONG)
        .expect("opening a FIFO never came back");
    // Some systems cannot lock a FIFO, others can. It is refused before that.
    assert!(
        matches!(&result, Err(LockError::Failed { reason, .. }) if reason == "not a regular file"),
        "a FIFO was answered with {result:?}"
    );
}

/// Someone deletes the lock file during a wait, and a third process locks the new one.
#[cfg(unix)]
#[test]
fn a_waiter_moves_on_to_the_new_file() {
    let (dir, locks) = setup();
    let mut first = Peer::start(dir.path());
    let mut second = Peer::start(dir.path());
    assert_eq!(first.ask("try demo"), "ok");
    let waiting = lock_in_background(&locks, "demo");
    assert_eq!(first.ask("waited-for demo"), "ok");
    fs::remove_file(locks.path("demo")).unwrap();
    assert_eq!(second.ask("try demo"), "ok");

    assert_eq!(first.ask("unlock demo"), "ok");
    let early = waiting.recv_timeout(Duration::from_millis(500));
    assert!(
        matches!(early, Err(RecvTimeoutError::Timeout)),
        "the lock of the deleted file was taken for the lock of the service"
    );
    assert_eq!(second.ask("unlock demo"), "ok");
    let ours = waiting.recv_timeout(LONG).unwrap().unwrap();
    assert_eq!(second.ask("try demo"), "busy");
    drop(ours);
}

/// Windows keeps the file in place instead.
#[cfg(windows)]
#[test]
fn a_held_lock_file_cannot_be_deleted() {
    let (_dir, locks) = setup();
    let held = locks.try_lock("demo").unwrap();
    assert!(fs::remove_file(locks.path("demo")).is_err());
    assert!(locks.path("demo").exists());
    drop(held);
}

#[test]
fn lock_files_have_the_names_every_version_uses() {
    let (dir, locks) = setup();
    for (slug, file) in [
        ("honeygain", "honeygain.lock"),
        ("earn_app-2", "earn_app-2.lock"),
        ("1up", "1up.lock"),
        ("x", "x.lock"),
        ("xray", "xray.lock"),
        ("x-ray", "x-782d726179.lock"),
        ("Demo", "x-44656d6f.lock"),
        ("-demo", "x-2d64656d6f.lock"),
        ("_demo", "x-5f64656d6f.lock"),
        // The file of the native list, which no service may share.
        ("_native-list", "x-5f6e61746976652d6c697374.lock"),
        ("a.b", "x-612e62.lock"),
        ("../up", "x-2e2e2f7570.lock"),
        ("a\n", "x-610a.lock"),
        ("\u{e9}", "x-c3a9.lock"),
        ("", "x-.lock"),
    ] {
        let expected = dir.path().join("data").join("locks").join(file);
        assert_eq!(locks.path(slug), expected, "{slug:?}");
        drop(locks.try_lock(slug).unwrap());
        assert!(expected.is_file(), "{slug:?}");
    }
}

#[cfg(unix)]
#[test]
fn lock_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, locks) = setup();
    let held = locks.try_lock("demo").unwrap();
    let waiting = lock_in_background(&locks, "demo");
    until(|| held.someone_waits());
    // Whoever may read a lock file can block the service.
    let folder = dir.path().join("data").join("locks");
    for (entry, mode) in [
        (folder.clone(), 0o700),
        (folder.join("demo.lock"), 0o600),
        (folder.join("demo.wait"), 0o600),
    ] {
        let found = fs::metadata(&entry).unwrap().permissions().mode() & 0o777;
        assert_eq!(found, mode, "{entry:?} has rights {found:o}");
    }
    drop(held);
    drop(waiting.recv_timeout(LONG).unwrap().unwrap());
}

#[test]
fn several_services_are_taken_in_one_order() {
    let (dir, locks) = setup();
    let mut one = Peer::start(dir.path());
    let mut two = Peer::start(dir.path());

    // Whoever waits for the first service does not hold the second one yet.
    let first = locks.try_lock("a").unwrap();
    one.send("both b a 1");
    until(|| first.someone_waits());
    assert_eq!(
        two.ask("try b"),
        "ok",
        "the second service was taken before the first one"
    );
    assert_eq!(two.ask("unlock b"), "ok");
    drop(first);
    assert_eq!(one.answer(), "ok");

    one.send("both a b 25");
    two.send("both b a 25");
    assert_eq!(one.answer(), "ok");
    assert_eq!(two.answer(), "ok");

    let twice = locks
        .lock_all(&["b", "a", "b"], Duration::ZERO, &|| false)
        .unwrap();
    let taken: Vec<_> = twice.iter().map(ServiceLock::slug).collect();
    assert_eq!(taken, ["a", "b"]);
    drop(twice);
}

#[test]
fn several_services_are_taken_together_or_not_at_all() {
    let (dir, locks) = setup();
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("try b"), "ok");
    let result =
        in_background(move || locks.lock_all(&["a", "b"], Duration::from_millis(50), &|| false))
            .recv_timeout(LONG)
            .expect("the wait did not end at its limit");
    assert_eq!(
        result.unwrap_err(),
        LockError::TimeOver { slug: "b".into() }
    );
    assert_eq!(other.ask("try a"), "ok", "the first service was kept");
}

/// Other programs lock the same file with the plain system call.
#[test]
fn a_plain_system_lock_on_the_file_counts() {
    let (dir, locks) = setup();
    let mut other = Peer::start(dir.path());
    let ours = locks.try_lock("demo").unwrap();
    assert_eq!(other.ask("system-try demo.lock"), "busy");
    drop(ours);
    assert_eq!(other.ask("system-try demo.lock"), "ok");
    assert!(is_busy(&locks.try_lock("demo")));
    let waiting = lock_in_background(&locks, "demo");
    assert_eq!(other.ask("system-unlock"), "ok");
    drop(waiting.recv_timeout(LONG).unwrap().unwrap());
}

#[test]
fn two_processes_lose_no_entry_of_the_native_list() {
    let (dir, locks) = setup();
    let mut one = Peer::start(dir.path());
    let mut two = Peer::start(dir.path());
    one.send("add a 100");
    two.send("add b 100");
    // Threads of one process write too.
    let ours = in_background(move || {
        for n in 0..20 {
            add_entry(&locks.try_lock(&format!("c{n}")).unwrap());
        }
    });
    let deadline = Duration::from_secs(60);
    assert_eq!(one.answer(), "ok");
    assert_eq!(two.answer(), "ok");
    ours.recv_timeout(deadline).unwrap();
    let list = native_registry::read(dir.path()).unwrap();
    assert_eq!(list.entries.len(), 220, "a writer lost an entry of another");
}

/// The list has a lock of its own, and only for the moment of a write.
#[test]
fn a_busy_native_list_refuses_a_write_and_no_service() {
    let (dir, locks) = setup();
    let mut other = Peer::start(dir.path());
    let held = locks.try_lock("demo").unwrap();
    add_entry(&held);
    let before = fs::read(dir.path().join("native/state.json")).unwrap();
    assert_eq!(other.ask("system-try _native-list.lock"), "ok");
    let refused = native_registry::update_entry(&held, |entry| *entry = None);
    assert!(
        matches!(
            refused,
            Err(RegistryError::Lock(LockError::Busy { ref slug })) if slug == "native/state.json"
        ),
        "{refused:?}"
    );
    let kept = native_registry::remove_list(&locks, Duration::from_millis(50), |_| true);
    assert!(
        matches!(kept, Err(RegistryError::Lock(LockError::TimeOver { .. }))),
        "{kept:?}"
    );
    assert_eq!(
        fs::read(dir.path().join("native/state.json")).unwrap(),
        before
    );
    drop(locks.try_lock("_native-list").unwrap());
    drop(locks.try_lock("other").unwrap());

    assert_eq!(other.ask("system-unlock"), "ok");
    native_registry::update_entry(&held, |entry| *entry = None).unwrap();
    // The write is over, so the list is free although the service is still held.
    assert_eq!(other.ask("system-try _native-list.lock"), "ok");
}

#[test]
fn a_native_list_that_cannot_be_read_is_never_written_over() {
    let (dir, locks) = setup();
    let list = dir.path().join("native/state.json");
    fs::create_dir(dir.path().join("native")).unwrap();
    let held = locks.try_lock("demo").unwrap();
    for bad in ["null", "", "{", r#"{"other": 1}"#] {
        fs::write(&list, bad).unwrap();
        let refused = native_registry::update_entry(&held, |entry| *entry = None);
        assert!(
            matches!(refused, Err(RegistryError::Unreadable(_))),
            "{bad:?} was answered with {refused:?}"
        );
        assert_eq!(fs::read_to_string(&list).unwrap(), bad);
    }
}

/// A link could name the list of another folder, and reading a pipe never ends.
#[cfg(unix)]
#[test]
fn a_native_list_that_is_a_link_or_a_pipe_is_refused() {
    let (dir, locks) = setup();
    let native = dir.path().join("native");
    let list = native.join("state.json");
    let elsewhere = tempfile::tempdir().unwrap();
    let theirs = elsewhere.path().join("state.json");
    fs::write(&theirs, r#"{"entries": {}}"#).unwrap();
    let refused = |what: &str| {
        let (locks, (tell, told)) = (locks.clone(), std::sync::mpsc::channel());
        std::thread::spawn(move || {
            let held = locks.try_lock("demo").unwrap();
            let done = native_registry::update_entry(&held, |entry| *entry = None);
            drop(held);
            tell.send(done).unwrap();
        });
        let done = told.recv_timeout(Duration::from_secs(20)).expect(what);
        assert!(
            matches!(done, Err(RegistryError::Unreadable(_))),
            "{what}: {done:?}"
        );
    };
    fs::create_dir(&native).unwrap();
    std::os::unix::fs::symlink(&theirs, &list).unwrap();
    refused("a link to a list");
    fs::remove_file(&list).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&list)
            .status()
            .unwrap()
            .success()
    );
    refused("a pipe");
    fs::remove_file(&list).unwrap();
    fs::remove_dir(&native).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &native).unwrap();
    refused("a link to a folder");
    assert_eq!(fs::read_to_string(&theirs).unwrap(), r#"{"entries": {}}"#);
}

#[test]
fn a_lock_counts_only_for_its_service_and_its_folder() {
    let (dir, locks) = setup();
    let (_elsewhere, others) = setup();
    let held = locks.try_lock("demo").unwrap();
    assert_eq!(locks.check(&held, "demo"), Ok(()));
    assert_eq!(ServiceLocks::new(dir.path()).check(&held, "demo"), Ok(()));
    let other_service = locks.check(&held, "other").unwrap_err();
    assert!(other_service.contains("does not cover"), "{other_service}");
    let other_folder = others.check(&held, "demo").unwrap_err();
    assert!(
        other_folder.contains("another data folder"),
        "{other_folder}"
    );
}

#[derive(Default)]
struct Hooks {
    wait: Duration,
    said: Arc<Mutex<Vec<String>>>,
    /// The app starts `demo` again, with a new process id, each time cleanup looks.
    restarts_in: Option<PathBuf>,
    /// Somebody opens CashPilot while the folder goes.
    opens: Option<Mutex<Peer>>,
    /// Must still exist when cleanup looks at a process: stop first, then delete.
    folder: Option<PathBuf>,
    /// Look at the real processes.
    live: bool,
    /// Somebody opens CashPilot for the first time, so its folder appears. When, and where.
    begins: Mutex<Option<(Begins, PathBuf)>>,
    /// Who did.
    begun: Mutex<Option<Peer>>,
}

/// The moment in a cleanup that found no data folder when it began.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Begins {
    /// Before the cleanup locks what is there.
    BeforeTheLock,
    /// After it found nothing to lock, and also nothing to stop. The number of times that the
    /// cleanup still asks for the home folder until then.
    AfterTheLock(u8),
}

impl Hooks {
    fn begin_at(&self, now: impl Fn(Begins) -> Option<Begins>) {
        let mut begins = self.begins.lock().unwrap();
        let Some((when, parent)) = begins.take() else {
            return;
        };
        if let Some(later) = now(when) {
            *begins = Some((later, parent));
            return;
        }
        let mut window = Peer::start(&data_folder(&parent));
        assert_eq!(window.ask("open"), "ok");
        *self.begun.lock().unwrap() = Some(window);
    }
}

impl UninstallHooks for Hooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        Ok(())
    }
    fn remove_containers(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    fn say_now(&self, line: &str) {
        self.said.lock().unwrap().push(line.to_owned());
    }
    fn process_identity(&self, pid: i32) -> ProcessProbe {
        if self.live {
            return LiveUninstallHooks.process_identity(pid);
        }
        ProcessProbe::NotFound
    }
    fn process_alive(&self, _pid: i32) -> bool {
        false
    }
    fn process_liveness(&self, pid: i32) -> PidLiveness {
        if let Some(folder) = &self.folder {
            assert!(folder.exists(), "the folder went before its process");
        }
        if let Some(app_dir) = &self.restarts_in {
            write_registry(app_dir, &[("demo", pid + 1)]);
        }
        PidLiveness::NotFound
    }
    fn stop_native_process(&self, _slug: &str, _pid: i32) -> Result<(), String> {
        Ok(())
    }
    fn remove_native_firewall(&self, _: &str, _: &str) -> Result<FirewallRemoval, String> {
        Ok(FirewallRemoval::Removed(String::new()))
    }
    fn service_lock_wait(&self) -> Duration {
        self.wait
    }
    fn installation_lock_wait(&self) -> Duration {
        self.begin_at(|when| (when != Begins::BeforeTheLock).then_some(when));
        self.wait
    }
    fn remove_dir_all(&self, dir: &Path) -> Result<(), String> {
        // In the middle of the erase. Once the folder has another name, whoever opens CashPilot
        // gets a new one, and that is not touched.
        if let Some(opens) = &self.opens
            && self.said.lock().unwrap().is_empty()
        {
            let answer = opens.lock().unwrap().ask("open");
            self.said.lock().unwrap().push(answer);
        }
        fs::remove_dir_all(dir).map_err(|e| e.to_string())
    }
    fn user_home(&self) -> Option<PathBuf> {
        self.begin_at(|when| match when {
            Begins::AfterTheLock(0) => None,
            Begins::AfterTheLock(n) => Some(Begins::AfterTheLock(n - 1)),
            Begins::BeforeTheLock => Some(when),
        });
        None
    }
}

fn write_registry(app_dir: &Path, earners: &[(&str, i32)]) {
    let entries: serde_json::Map<String, serde_json::Value> = earners
        .iter()
        .map(|(slug, pid)| {
            fs::create_dir_all(app_dir.join("native").join(slug)).unwrap();
            let entry = serde_json::json!({ "slug": slug, "pid": pid });
            ((*slug).to_owned(), entry)
        })
        .collect();
    let json = serde_json::json!({ "entries": entries });
    fs::write(app_dir.join("native/state.json"), json.to_string()).unwrap();
}

fn uninstall_in_background(
    app_dir: &Path,
    wait: Duration,
) -> Receiver<Result<NativeRemovalSummary, String>> {
    let hooks = Hooks {
        wait,
        ..Hooks::default()
    };
    uninstall_with(app_dir, hooks)
}

fn uninstall_with(app_dir: &Path, hooks: Hooks) -> Receiver<Result<NativeRemovalSummary, String>> {
    let app_dir = app_dir.to_owned();
    in_background(move || remove_native_earners_with_hooks(&app_dir, &hooks))
}

#[test]
fn uninstall_waits_for_a_change_in_another_process() {
    let (dir, _locks) = setup();
    let mut other = Peer::start(dir.path());
    write_registry(dir.path(), &[("demo", 0)]);
    assert_eq!(other.ask("try demo"), "ok");
    let hooks = Hooks {
        wait: LONG,
        folder: Some(dir.path().join("native/demo")),
        ..Hooks::default()
    };
    let removal = uninstall_with(dir.path(), hooks);
    let early = removal.recv_timeout(Duration::from_millis(300));
    assert!(
        matches!(early, Err(RecvTimeoutError::Timeout)),
        "the earner was removed during a change of it"
    );
    assert_eq!(other.ask("waited-for demo"), "ok");
    assert!(dir.path().join("native/demo").exists());

    // The change ends with another process id, and a new earner was added meanwhile.
    write_registry(dir.path(), &[("another", 0), ("demo", 4242)]);
    assert_eq!(other.ask("unlock demo"), "ok");
    let summary = removal.recv_timeout(LONG).unwrap().unwrap();
    assert_eq!(summary.removed, ["demo", "another"]);
    assert!(
        summary.notes.iter().any(|note| note.contains("4242")),
        "cleanup used what the registry said before the wait: {:?}",
        summary.notes
    );
    assert!(!dir.path().join("native/another").exists());
    assert!(!dir.path().join("native/state.json").exists());
}

#[test]
fn uninstall_keeps_an_earner_whose_lock_it_does_not_get() {
    let (dir, _locks) = setup();
    let mut other = Peer::start(dir.path());
    write_registry(dir.path(), &[("demo", 0), ("free", 0)]);
    assert_eq!(other.ask("try demo"), "ok");
    let result = uninstall_in_background(dir.path(), Duration::from_millis(50))
        .recv_timeout(LONG)
        .unwrap();
    let error = result.err().expect("a busy earner was reported as removed");
    assert!(error.contains("demo is still running"), "{error}");
    assert!(dir.path().join("native/demo").exists());
    assert!(!dir.path().join("native/free").exists());
    assert!(dir.path().join("native/state.json").exists());

    // A lock that does not work is no permission either.
    let (dir, _locks) = setup();
    write_registry(dir.path(), &[("demo", 0)]);
    fs::write(dir.path().join("data"), b"").unwrap();
    let result = uninstall_in_background(dir.path(), LONG)
        .recv_timeout(LONG)
        .unwrap();
    let error = result.err().expect("the earner was removed without a lock");
    assert!(
        error.contains("the lock of demo cannot be taken"),
        "{error}"
    );
    assert!(dir.path().join("native/demo").exists());
}

#[test]
fn uninstall_removes_an_earner_that_was_added_again() {
    let (dir, _locks) = setup();
    let alpha = dir.path().join("native/alpha");
    let mut other = Peer::start(dir.path());
    write_registry(dir.path(), &[("alpha", 0), ("beta", 0)]);
    assert_eq!(other.ask("try beta"), "ok");
    let removal = uninstall_in_background(dir.path(), LONG);
    assert_eq!(other.ask("waited-for beta"), "ok");
    assert!(!alpha.exists());

    write_registry(dir.path(), &[("alpha", 9999), ("beta", 0)]);
    assert_eq!(other.ask("unlock beta"), "ok");
    let summary = removal.recv_timeout(LONG).unwrap().unwrap();
    assert!(
        summary.notes.iter().any(|note| note.contains("9999")),
        "the new process was never looked at: {:?}",
        summary.notes
    );
    assert!(!alpha.exists());
    assert_eq!(summary.removed, ["alpha", "beta"]);
}

/// The change cleanup waited for may be the start of the earner. Then the entry it could
/// not handle is a new one afterwards, and nothing is left to report.
#[test]
fn uninstall_forgets_a_failure_it_could_repair() {
    let (dir, _locks) = setup();
    let mut one = Peer::start(dir.path());
    let mut two = Peer::start(dir.path());
    // Without a lock file cleanup cannot take `alpha`.
    let lock_file = dir.path().join("data/locks/alpha.lock");
    fs::create_dir_all(&lock_file).unwrap();
    write_registry(dir.path(), &[("alpha", 0), ("beta", 0)]);
    assert_eq!(one.ask("try beta"), "ok");
    let removal = uninstall_in_background(dir.path(), LONG);
    assert_eq!(one.ask("waited-for beta"), "ok");
    fs::remove_dir(&lock_file).unwrap();
    assert_eq!(two.ask("try alpha"), "ok");
    write_registry(dir.path(), &[("alpha", 9999), ("beta", 0)]);
    assert_eq!(two.ask("unlock alpha"), "ok");
    assert_eq!(one.ask("unlock beta"), "ok");
    let result = removal.recv_timeout(LONG).unwrap();
    assert_eq!(result.map(|done| done.removed).unwrap(), ["beta", "alpha"]);
    assert!(!dir.path().join("native/state.json").exists());
}

/// Another process starts an earner again that cleanup has already removed, and is not done
/// when cleanup is. The registry must stay until that start is in it.
#[test]
fn uninstall_keeps_the_registry_while_a_removed_earner_changes() {
    let (dir, _locks) = setup();
    let registry = dir.path().join("native/state.json");
    let mut one = Peer::start(dir.path());
    let mut two = Peer::start(dir.path());
    write_registry(dir.path(), &[("alpha", 0), ("beta", 0)]);
    assert_eq!(one.ask("try beta"), "ok");
    let removal = uninstall_in_background(dir.path(), LONG);
    assert_eq!(one.ask("waited-for beta"), "ok");
    assert_eq!(two.ask("try alpha"), "ok");
    assert_eq!(one.ask("unlock beta"), "ok");
    let early = removal.recv_timeout(Duration::from_millis(500));
    assert!(
        matches!(early, Err(RecvTimeoutError::Timeout)),
        "cleanup ended during a change of an earner it had removed"
    );
    assert_eq!(two.ask("waited-for alpha"), "ok");
    assert!(registry.exists());

    write_registry(dir.path(), &[("alpha", 9999), ("beta", 0)]);
    assert_eq!(two.ask("unlock alpha"), "ok");
    let summary = removal.recv_timeout(LONG).unwrap().unwrap();
    assert!(
        summary.notes.iter().any(|note| note.contains("9999")),
        "the new process was never looked at: {:?}",
        summary.notes
    );
    assert!(!dir.path().join("native/alpha").exists());
    assert!(!registry.exists());

    // A change that does not end in time keeps the registry.
    let mut other = Peer::start(dir.path());
    write_registry(dir.path(), &[("alpha", 0), ("beta", 0)]);
    assert_eq!(one.ask("try beta"), "ok");
    let removal = uninstall_in_background(dir.path(), Duration::from_secs(3));
    assert_eq!(one.ask("waited-for beta"), "ok");
    assert_eq!(other.ask("try alpha"), "ok");
    assert_eq!(one.ask("unlock beta"), "ok");
    let error = removal.recv_timeout(LONG).unwrap().err().unwrap();
    assert!(error.contains("alpha is still running"), "{error}");
    assert!(registry.exists());
}

/// A service that was never in the list appears in it just before the list goes. Whoever
/// adds it holds that service, so cleanup must let go of the list before it waits for it.
#[test]
fn uninstall_sees_an_earner_that_is_new_to_the_list() {
    let (dir, _locks) = setup();
    let registry = dir.path().join("native/state.json");
    let mut one = Peer::start(dir.path());
    let mut two = Peer::start(dir.path());
    write_registry(dir.path(), &[("alpha", 0)]);
    assert_eq!(one.ask("try new"), "ok");
    assert_eq!(two.ask("system-try _native-list.lock"), "ok");
    let removal = uninstall_in_background(dir.path(), LONG);
    until(|| !dir.path().join("native/alpha").exists());
    let early = removal.recv_timeout(Duration::from_millis(500));
    assert!(
        matches!(early, Err(RecvTimeoutError::Timeout)),
        "the list went while another process was writing it"
    );
    write_registry(dir.path(), &[("alpha", 0), ("new", 0)]);
    fs::remove_dir(dir.path().join("native/alpha")).unwrap();
    assert_eq!(two.ask("system-unlock"), "ok");

    assert_eq!(one.ask("waited-for new"), "ok");
    assert_eq!(two.ask("try alpha"), "ok", "cleanup kept another service");
    assert_eq!(two.ask("unlock alpha"), "ok");
    assert_eq!(one.ask("add-held new"), "ok", "cleanup kept the list");
    assert!(registry.exists());
    assert_eq!(one.ask("unlock new"), "ok");
    let summary = removal.recv_timeout(LONG).unwrap().unwrap();
    assert_eq!(summary.removed, ["alpha", "new"]);
    assert!(
        summary.notes.iter().any(|note| note.contains("9999")),
        "the new process was never looked at: {:?}",
        summary.notes
    );
    assert!(!dir.path().join("native/new").exists());
    assert!(!registry.exists());
}

#[test]
fn uninstall_ends_although_an_earner_keeps_coming_back() {
    let (dir, _locks) = setup();
    write_registry(dir.path(), &[("demo", 1)]);
    let hooks = Hooks {
        wait: Duration::from_millis(200),
        restarts_in: Some(dir.path().to_owned()),
        ..Hooks::default()
    };
    let error = uninstall_with(dir.path(), hooks)
        .recv_timeout(LONG)
        .expect("cleanup never ended")
        .err()
        .expect("an earner that is still there was reported as removed");
    assert!(error.contains("still changing: demo"), "{error}");
    assert!(dir.path().join("native/state.json").exists());
}

/// Another process adds an earner each time right before the list goes, and takes it back before
/// cleanup reads the list again. So no round ever finds something to do, and cleanup still ends.
#[test]
fn uninstall_ends_although_the_list_changes_at_every_last_look() {
    let (dir, _locks) = setup();
    write_registry(dir.path(), &[("demo", 0)]);
    let (app, looks) = (dir.path().to_owned(), Rc::new(Cell::new(0)));
    let seen = looks.clone();
    set_hook(Some(Box::new(move |point| {
        // Without an end of its own, cleanup would go on for ever here.
        if point == "last look native" && seen.get() < 50 {
            seen.set(seen.get() + 1);
            write_registry(&app, &[("demo", 0), ("new", 0)]);
        } else if point == "looked native" && seen.get() < 50 {
            write_registry(&app, &[("demo", 0)]);
        }
        Ok(())
    })));
    let hooks = Hooks {
        wait: Duration::ZERO,
        ..Hooks::default()
    };
    let removal = remove_native_earners_with_hooks(dir.path(), &hooks);
    set_hook(None);
    let error = removal
        .err()
        .expect("a list that somebody still changes was reported as removed");
    assert!(error.contains("still changing"), "{error}");
    assert_eq!(looks.get(), 2, "one more look after the time is over");
    assert!(dir.path().join("native/state.json").exists());
}

#[test]
fn uninstall_removes_the_folder_of_an_earner_that_left_the_registry() {
    let (dir, _locks) = setup();
    let mut other = Peer::start(dir.path());
    write_registry(dir.path(), &[("demo", 0)]);
    assert_eq!(other.ask("try demo"), "ok");
    let removal = uninstall_in_background(dir.path(), LONG);
    assert_eq!(other.ask("waited-for demo"), "ok");
    write_registry(dir.path(), &[]);
    assert_eq!(other.ask("unlock demo"), "ok");
    let summary = removal.recv_timeout(LONG).unwrap().unwrap();
    assert!(
        !dir.path().join("native/demo").exists(),
        "the folder stayed although cleanup reported success"
    );
    assert_eq!(summary.removed, ["demo"]);
}

/// The folder of an earner without an entry gets the same check as any other.
#[cfg(unix)]
#[test]
fn uninstall_follows_no_link_of_an_earner_that_left_the_registry() {
    let (dir, _locks) = setup();
    let victim = dir.path().join("victim");
    fs::create_dir(&victim).unwrap();
    let mut other = Peer::start(dir.path());
    write_registry(dir.path(), &[("demo", 0)]);
    assert_eq!(other.ask("try demo"), "ok");
    let removal = uninstall_in_background(dir.path(), LONG);
    assert_eq!(other.ask("waited-for demo"), "ok");
    write_registry(dir.path(), &[]);
    fs::remove_dir(dir.path().join("native/demo")).unwrap();
    std::os::unix::fs::symlink(&victim, dir.path().join("native/demo")).unwrap();
    assert_eq!(other.ask("unlock demo"), "ok");
    let error = removal
        .recv_timeout(LONG)
        .unwrap()
        .err()
        .expect("a link in place of the folder was accepted");
    assert!(error.contains("symlinked"), "{error}");
    assert!(victim.exists());
}

/// One limit for all earners together. After it a free earner still goes.
#[test]
fn uninstall_waits_once_for_all_earners_together() {
    let (dir, _locks) = setup();
    let mut other = Peer::start(dir.path());
    write_registry(dir.path(), &[("a", 0), ("b", 0), ("c", 0), ("free", 0)]);
    for slug in ["a", "b", "c"] {
        assert_eq!(other.ask(&format!("try {slug}")), "ok");
    }
    let said = Arc::default();
    let hooks = Hooks {
        wait: Duration::from_millis(1500),
        said: Arc::clone(&said),
        ..Hooks::default()
    };
    let error = uninstall_with(dir.path(), hooks)
        .recv_timeout(LONG)
        .unwrap()
        .err()
        .expect("busy earners were reported as removed");
    // A line comes after one second, so only the first wait was long enough for one.
    assert_eq!(
        *said.lock().unwrap(),
        ["Waiting for another change of a."],
        "every earner got a wait of its own"
    );
    for slug in ["a", "b", "c"] {
        assert!(
            error.contains(&format!("another change of {slug} is still running")),
            "{error}"
        );
        assert!(dir.path().join("native").join(slug).exists());
    }
    assert!(!dir.path().join("native/free").exists());
    assert!(dir.path().join("native/state.json").exists());
}

/// Whoever reads the output of the cleanup, such as an installer, sees at once why
/// nothing happens.
#[test]
fn uninstall_says_what_it_waits_for_while_it_waits() {
    let (dir, locks) = setup();
    write_registry(dir.path(), &[("demo", 0)]);
    let held = locks.try_lock("demo").unwrap();
    let mut cleanup = Peer::start(dir.path());
    assert_eq!(cleanup.ask("try other"), "ok");
    cleanup.send("uninstall");
    let (mut cleanup, line) = in_background(move || {
        let mut line = String::new();
        while line.trim().is_empty() {
            line.clear();
            assert_ne!(cleanup.output.read_line(&mut line).unwrap(), 0);
        }
        (cleanup, line)
    })
    .recv_timeout(LONG)
    .expect("cleanup waits without a word");
    assert_eq!(line.trim_end(), "Waiting for another change of demo.");
    assert!(dir.path().join("native/demo").exists());
    drop(held);
    assert_eq!(cleanup.answer(), "ok");
}

/// The background helper of the account.
#[derive(Default)]
struct Registered {
    installed: Cell<bool>,
    running: Cell<bool>,
    /// Nobody can say what it does.
    unknown: bool,
    /// What the service manager says that it runs.
    is: Option<RunningHelper>,
    calls: RefCell<Vec<&'static str>>,
}

impl Registered {
    fn new(running: bool) -> Self {
        Self {
            installed: Cell::new(true),
            running: Cell::new(running),
            ..Self::default()
        }
    }
}

impl HelperManager for Registered {
    fn running_helper(&self, _: Duration) -> Result<Option<RunningHelper>, String> {
        Ok(self.is.clone())
    }
    fn status(&self) -> Result<HelperStatus, String> {
        if self.unknown {
            return Err("no answer".to_owned());
        }
        Ok(HelperStatus {
            installed: self.installed.get(),
            running: self.running.get(),
            label: "the registered one".to_owned(),
        })
    }
    fn stop(&self) -> Result<(), String> {
        self.calls.borrow_mut().push("stop");
        self.running.set(false);
        Ok(())
    }
    fn uninstall(&self) -> Result<(), String> {
        self.calls.borrow_mut().push("remove");
        self.installed.set(false);
        Ok(())
    }
    fn install(&self, _: &str, _: &[String]) -> Result<(), String> {
        unreachable!("a cleanup installs nothing")
    }
}

/// `--delete-data` alone keeps the keychain entries, so it never asks.
struct NoKeychain;

impl KeychainBackend for NoKeychain {
    fn is_always_present(&self) -> bool {
        unreachable!()
    }
    fn get(&self, _: &str, _: &str) -> Result<Secret, KeychainError> {
        unreachable!()
    }
    fn set(&self, _: &str, _: &str, _: &Secret) -> Result<(), KeychainError> {
        unreachable!()
    }
    fn delete(&self, _: &str, _: &str) -> Result<(), KeychainError> {
        unreachable!()
    }
}

/// A data folder with something of everything in it, and its path.
fn data_folder(parent: &Path) -> PathBuf {
    let app = parent.canonicalize().unwrap().join("CashPilot");
    fs::create_dir_all(app.join("data")).unwrap();
    fs::write(app.join("config.json"), "{}").unwrap();
    fs::write(app.join("data").join("cashpilot-desktop.db"), "readings").unwrap();
    app
}

fn delete_data(app: &Path, hooks: &Hooks) -> UninstallReport {
    delete_data_and(app, hooks, &Registered::default())
}

fn delete_data_and(app: &Path, hooks: &Hooks, helper: &Registered) -> UninstallReport {
    let opts = UninstallOptions {
        delete_data: true,
        ..UninstallOptions::default()
    };
    run_uninstall(app, &opts, helper, &NoKeychain, hooks)
}

/// The data stay while another process has the folder: a window, a helper that nobody
/// registered, and a lock that nobody can check. Without them they go.
#[test]
fn the_data_of_an_open_cashpilot_are_not_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let app = data_folder(dir.path());
    let mut other = Peer::start(&app);
    let refused = |what: &str| {
        let report = delete_data(&app, &Hooks::default());
        assert_eq!(report.exit_code, EXIT_IN_USE, "{what}: {report:?}");
        assert!(report.failures[0].contains("Close it"), "{report:?}");
        assert_eq!(fs::read(app.join("config.json")).unwrap(), b"{}", "{what}");
        let readings = fs::read(app.join("data").join("cashpilot-desktop.db"));
        assert_eq!(readings.unwrap(), b"readings", "{what}");
        assert!(!app.join(".cashpilot-erasing").exists(), "{what}");
    };
    assert_eq!(other.ask("open"), "ok");
    refused("a window");
    assert_eq!(other.ask("close"), "ok");
    assert_eq!(other.ask("help"), "ok");
    refused("a helper");
    assert_eq!(other.ask("stop-help"), "ok");

    let lock = app.join(HELPER_LOCK_FILE);
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    refused("a lock that cannot be opened");
    fs::remove_dir(&lock).unwrap();

    let report = delete_data(&app, &Hooks::default());
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert!(!app.exists());
}

fn running(is: Option<RunningHelper>) -> Registered {
    Registered {
        is,
        ..Registered::new(true)
    }
}

/// A helper has the folder. The registered one is touched only when it is surely that one.
#[test]
fn a_helper_started_by_hand_is_seen_before_the_registered_one_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let app = data_folder(dir.path());
    let mut other = Peer::start(&app);
    assert_eq!(other.ask("help"), "ok");
    let holder = RunningHelper::Process(other.child.id());
    let program = std::env::current_exe().unwrap().display().to_string();
    let record = app.join(HELPER_RUN_RECORD);
    let note = fs::read_to_string(&record).unwrap();
    let started = current_start_time_ms().unwrap();
    let of_a_process_that_ended = {
        let mut note: serde_json::Value = serde_json::from_str(&note).unwrap();
        note["started"] = (note["started"].as_i64().unwrap() - started.min(60_000)).into();
        note.to_string()
    };
    let unknown = Registered {
        unknown: true,
        ..Registered::new(true)
    };
    let us = RunningHelper::Process(std::process::id());
    let elsewhere = RunningHelper::Program("/another/program".to_owned());
    for (what, helper, note, touched) in [
        ("it does not run", Registered::new(false), &*note, false),
        ("no answer", unknown, &note, false),
        ("another process", running(Some(us)), &note, false),
        ("another program", running(Some(elsewhere)), &note, false),
        ("no process named", running(None), &note, false),
        ("no note", running(Some(holder.clone())), "", false),
        (
            "an old note",
            running(Some(holder.clone())),
            &of_a_process_that_ended,
            false,
        ),
        // Surely the same one, but it does not end.
        ("the holder", running(Some(holder)), &note, true),
        (
            "its program",
            running(Some(RunningHelper::Program(program))),
            &note,
            true,
        ),
    ] {
        fs::write(&record, note).unwrap();
        let hooks = Hooks {
            live: true,
            ..Hooks::default()
        };
        let report = delete_data_and(&app, &hooks, &helper);
        assert_eq!(report.exit_code, EXIT_IN_USE, "{what}: {report:?}");
        let calls: &[&str] = if touched { &["stop", "remove"] } else { &[] };
        assert_eq!(*helper.calls.borrow(), calls, "{what}: {report:?}");
        let said = report.lines.iter().any(|l| l.starts_with("Removed"));
        assert_eq!(said, touched, "{what}: {report:?}");
        assert_eq!(fs::read(app.join("config.json")).unwrap(), b"{}");
    }
}

/// A helper may end when it gives way, and only a service manager starts it again. So one that
/// somebody started by hand is not asked to: its data would go as if nobody used them.
#[test]
fn a_helper_started_by_hand_is_not_asked_to_give_way() {
    let dir = tempfile::tempdir().unwrap();
    let app = data_folder(dir.path());
    let mut other = Peer::start(&app);
    assert_eq!(other.ask("work-until-a-window"), "ok");
    let delete = |helper: &Registered| {
        let hooks = Hooks {
            wait: LONG,
            live: true,
            ..Hooks::default()
        };
        delete_data_and(&app, &hooks, helper)
    };
    let beside_it = running(Some(RunningHelper::Process(std::process::id())));
    for helper in [Registered::default(), Registered::new(false), beside_it] {
        let report = delete(&helper);
        assert_eq!(report.exit_code, EXIT_IN_USE, "{report:?}");
        assert_eq!(fs::read(app.join("config.json")).unwrap(), b"{}");
        let ended = other.child.try_wait().unwrap();
        assert!(ended.is_none(), "it was asked to give way: {ended:?}");
        assert!(HelperLock::try_take(&app).unwrap().is_none());
    }
    // The registered one is told to end anyway.
    let holder = RunningHelper::Process(other.child.id());
    let report = delete(&running(Some(holder)));
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert!(!app.exists());
    assert_eq!(other.child.wait().unwrap().code(), Some(1));
}

/// From the first look on nobody can begin as the helper, also not while the cleanup waits.
#[test]
fn the_free_lock_of_the_helper_is_kept_until_the_data_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let app = data_folder(dir.path());
    let mut works = Peer::start(&app);
    let mut other = Peer::start(&app);
    assert_eq!(works.ask("work"), "ok");
    let folder = app.clone();
    let cleanup = in_background(move || {
        let hooks = Hooks {
            wait: LONG,
            ..Hooks::default()
        };
        // The report of a test double stays on its thread.
        let report = delete_data(&folder, &hooks);
        (report.exit_code, format!("{report:?}"))
    });
    // The cleanup wants the folder now, and waits for the work.
    until(|| window_is_there(&app).unwrap());
    assert_eq!(other.ask("help"), "busy");
    assert_eq!(works.ask("close"), "ok");
    let (code, report) = cleanup.recv_timeout(LONG).unwrap();
    assert_eq!(code, 0, "{report}");
    assert!(!app.exists());
}

/// There was no data folder, and then somebody opens CashPilot while the cleanup runs. What that
/// one begins with stays.
#[test]
fn the_data_of_a_cashpilot_that_opens_during_the_cleanup_stay() {
    for (begins, exit_code, said) in [
        (Begins::BeforeTheLock, EXIT_IN_USE, "Close it"),
        (Begins::AfterTheLock(2), EXIT_REPLACED, "deleted no data"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let app = parent.join("CashPilot");
        let hooks = Hooks {
            begins: Mutex::new(Some((begins, parent))),
            ..Hooks::default()
        };
        let helper = Registered::new(false);
        let report = delete_data_and(&app, &hooks, &helper);
        assert!(hooks.begun.lock().unwrap().is_some(), "{begins:?}");
        assert_eq!(report.exit_code, exit_code, "{begins:?}: {report:?}");
        assert!(report.failures[0].contains(said), "{begins:?}: {report:?}");
        assert_eq!(fs::read(app.join("config.json")).unwrap(), b"{}");
        let readings = fs::read(app.join("data").join("cashpilot-desktop.db"));
        assert_eq!(readings.unwrap(), b"readings", "{begins:?}");
        assert!(!app.join(".cashpilot-erasing").exists(), "{begins:?}");
        if begins == Begins::BeforeTheLock {
            assert_eq!(*helper.calls.borrow(), [""; 0], "something was stopped");
        }
    }
}

#[test]
fn a_cleanup_without_a_data_folder_ends_well() {
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().canonicalize().unwrap().join("CashPilot");
    let report = delete_data(&app, &Hooks::default());
    assert_eq!(report.exit_code, 0, "{report:?}");
    let said = |line: &String| line.starts_with("Data folder does not exist");
    assert!(report.lines.iter().any(said), "{report:?}");
    assert!(!app.exists());
}

/// The locks stay until the folder is gone, so nobody opens CashPilot on half of its data.
#[test]
fn nobody_opens_cashpilot_while_its_data_go() {
    let dir = tempfile::tempdir().unwrap();
    let app = data_folder(dir.path());
    let hooks = Hooks {
        opens: Some(Mutex::new(Peer::start(&app))),
        ..Hooks::default()
    };
    let report = delete_data(&app, &hooks);
    assert_eq!(report.exit_code, 0, "{report:?}");
    assert_eq!(*hooks.said.lock().unwrap(), ["busy"]);
    assert!(!app.exists());
}
