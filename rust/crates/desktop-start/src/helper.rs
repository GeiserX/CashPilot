//! The background helper: the app without a window, for as long as no window is open.
//!
//! One process at a time runs the app on a data folder. A window always wins: the helper sees its
//! lock, stops in order and waits until the window is gone. Then it begins again, with a new app
//! and a new runtime, because an app starts only once.
//!
//! Go runs the helper and the window side by side on one folder and shares the work between them
//! with locks around each step.

use crate::program::OwnProgram;
use crate::unread::{ForTheWindow, without_secrets};
use crate::{Desktop, Parts};
use cashpilot_desktop_app::{AppEvent, EventSink, SHUTDOWN_WAIT, StartupOptions};
use cashpilot_desktop_runtime::turn::{HelperLock, WorkTurn, window_is_there};
use std::io;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

/// How often the helper looks for a window.
pub const LOOK: Duration = Duration::from_secs(1);
/// How long the tasks of the app have to end once the store is closed.
const TASKS_END: Duration = Duration::from_secs(2);
/// How long a whole stop may take. It is less than the 15 seconds that a program with an ordered
/// stop gets from us, and the 20 seconds that launchd gives.
const STOP_LIMIT: Duration = Duration::from_secs(SHUTDOWN_WAIT.as_secs() + 4);

/// What the user would read in the window goes to the log of the service.
pub struct LogEvents;

impl EventSink for LogEvents {
    fn emit(&self, event: AppEvent) {
        match event {
            AppEvent::Error { scope, error: text }
            | AppEvent::Notice {
                scope,
                message: text,
            } => eprintln!("{}", log_line(&scope, &text)),
            _ => {}
        }
    }
}

/// The log stays on the disk, so no login and no key of an address goes there.
fn log_line(scope: &str, text: &str) -> String {
    format!("{scope}: {}", without_secrets(text))
}

/// Whether the system asked this process to end.
#[derive(Clone)]
pub struct EndSignal(Arc<(Mutex<Asked>, Condvar)>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// Nothing of the app runs, so a signal ends the process at once.
    Idle,
    /// The app runs, and is stopped in order first.
    Working,
    End,
}

impl EndSignal {
    /// Listen until the process ends. Call it once. A handler stays for good, so all signals come
    /// here, also between two rounds.
    pub fn listen() -> io::Result<Self> {
        let this = Self(Arc::new((Mutex::new(Asked::Idle), Condvar::new())));
        let on = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (tell, listens) = mpsc::channel();
        let heard = this.clone();
        std::thread::Builder::new()
            .name("signals".to_owned())
            .spawn(move || {
                on.block_on(async move {
                    let mut signals = match Signals::new() {
                        Ok(signals) => signals,
                        Err(e) => return drop(tell.send(Err(e))),
                    };
                    let _ = tell.send(Ok(()));
                    while signals.next().await {
                        heard.came();
                    }
                });
            })?;
        listens.recv().map_err(io::Error::other)??;
        Ok(this)
    }

    fn state(&self) -> MutexGuard<'_, Asked> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn came(&self) {
        let mut state = self.state();
        if *state == Asked::Idle {
            std::process::exit(0);
        }
        *state = Asked::End;
        self.0.1.notify_all();
    }

    /// The app begins. From here on a signal waits for [`Self::wait`].
    fn begin(&self) {
        *self.state() = Asked::Working;
    }

    /// Nothing of the app runs any more. A signal that came meanwhile ends the process.
    fn end(&self) {
        let mut state = self.state();
        if *state == Asked::End {
            std::process::exit(0);
        }
        *state = Asked::Idle;
    }

    /// Wait for a signal, `limit` at most.
    fn wait(&self, limit: Duration) -> bool {
        let quiet = |asked: &mut Asked| *asked != Asked::End;
        let waited = self.0.1.wait_timeout_while(self.state(), limit, quiet);
        *waited.unwrap_or_else(PoisonError::into_inner).0 == Asked::End
    }
}

#[cfg(unix)]
struct Signals([tokio::signal::unix::Signal; 2]);

#[cfg(unix)]
impl Signals {
    fn new() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self([
            signal(SignalKind::interrupt())?,
            signal(SignalKind::terminate())?,
        ]))
    }

    async fn next(&mut self) -> bool {
        let [interrupt, terminate] = &mut self.0;
        tokio::select! {
            came = interrupt.recv() => came.is_some(),
            came = terminate.recv() => came.is_some(),
        }
    }
}

/// The task scheduler has no signal: it ends the process hard. The next start puts in order what
/// was cut off, as after a crash.
#[cfg(windows)]
struct Signals(tokio::signal::windows::CtrlC);

#[cfg(windows)]
impl Signals {
    fn new() -> io::Result<Self> {
        tokio::signal::windows::ctrl_c().map(Self)
    }

    async fn next(&mut self) -> bool {
        self.0.recv().await.is_some()
    }
}

/// Wait until no window has the folder or wants it. An error: the locks cannot be checked, so
/// somebody can have them, and nothing begins.
pub fn wait_for_the_work(
    app_dir: &Path,
    lock: &HelperLock,
    signal: &EndSignal,
    program: &mut OwnProgram,
) -> io::Result<WorkTurn> {
    loop {
        if let Some(turn) = WorkTurn::for_helper(app_dir, lock)? {
            return Ok(turn);
        }
        if program.is_replaced() {
            make_room_for_the_new_program();
        }
        // Idle: a signal ends the process.
        signal.wait(LOOK);
    }
}

/// Run the app until a window wants the folder, then stop it in order and free `turn`. After a
/// signal, or when an update replaced the program, the process ends here, also in order. An
/// error: the app did not start.
pub fn work(
    turn: WorkTurn,
    parts: Parts,
    opts: StartupOptions,
    events: Arc<dyn EventSink>,
    signal: &EndSignal,
    program: &mut OwnProgram,
) -> Result<(), String> {
    let on = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))?;
    let app_dir = opts.app_dir.clone();
    signal.begin();
    let events = Arc::new(ForTheWindow::new(&app_dir, events));
    let desktop = {
        let _in = on.enter();
        Desktop::new(parts, events)
    };
    let started = desktop.start(opts, on.handle(), &turn);
    // The effects of a pairing change that this start completes are not delivered here: removing
    // the firewall rule asks the user for a password. Its note stays, and the window does it. The
    // text has no such note, also not when the start fails after it. A process that is killed
    // between the two loses the text.
    desktop.app.say_startup_notice();
    let mut replaced = false;
    #[cfg(target_os = "macos")]
    let mut retiring = None;
    while started.is_ok() && !signal.wait(LOOK) {
        // Not in the middle of a step, such as a deploy, and none begins after this.
        replaced = program.is_replaced() && desktop.app.running().close_when_idle();
        if replaced {
            break;
        }
        #[cfg(target_os = "macos")]
        if let Some(watch) = &mut program.trash
            && let Some(lock) = watch.ready(&app_dir)
            && desktop.app.running().close_when_idle()
        {
            if on.block_on(desktop.native.stop_children()) {
                retiring = Some(lock);
            }
            break;
        }
        match window_is_there(&app_dir) {
            Ok(false) => {}
            Ok(true) => break,
            // One can be there.
            Err(e) => {
                eprintln!("background helper: cannot look for a window: {e}");
                break;
            }
        }
    }
    program.stop_asking();
    stop(desktop, on);
    #[cfg(target_os = "macos")]
    if let (Some(watch), Some(lock)) = (&program.trash, retiring) {
        // bootout signals this process. The app has stopped, so it can end at once.
        signal.end();
        watch.retire(&app_dir, lock);
    }
    drop(turn);
    signal.end();
    if replaced {
        make_room_for_the_new_program();
    }
    started
}

/// Cancel, wait for the steps that run, close the store, and end the tasks and their ports. What
/// takes too long ends with the process, because the next one may not begin beside it. The service
/// manager starts the helper again.
///
/// The programs of the services that run without Docker go on. The next one looks after them.
fn stop(desktop: Desktop, on: tokio::runtime::Runtime) {
    let (done, ended) = mpsc::channel::<()>();
    let late = std::thread::spawn(move || {
        if ended.recv_timeout(STOP_LIMIT) == Err(mpsc::RecvTimeoutError::Timeout) {
            give_up();
        }
    });
    if let Err(e) = desktop.app.shutdown() {
        eprintln!("background helper: {e}");
    }
    if desktop.app.running().count() > 0 {
        give_up();
    }
    drop(desktop);
    let began = Instant::now();
    on.shutdown_timeout(TASKS_END);
    if began.elapsed() >= TASKS_END {
        give_up();
    }
    drop(done);
    let _ = late.join();
}

/// The service manager starts the helper again, and that is the new program. The task scheduler of
/// Windows does so only after a failure, so this ends as one.
pub fn make_room_for_the_new_program() -> ! {
    eprintln!("background helper: an update replaced this program, so the new one takes over");
    std::process::exit(1);
}

fn give_up() -> ! {
    eprintln!("background helper: a step did not end in time, so the process ends");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_the_log_has_no_login_and_no_key() {
        let hidden = ["hid", "den"].concat();
        let said = format!("no answer from http://me:{hidden}@proxy:8080/a?token={hidden}");
        assert_eq!(
            log_line("catalog", &said),
            "catalog: no answer from http://proxy:8080/a?token=REDACTED"
        );
    }
}
