//! The background helper and the window on one data folder, each in a process of its own: exactly
//! one of them runs the app. Each has a Docker of its own here, so its requests say who works.

mod support;

use cashpilot_desktop_app::{DesktopApp, SHUTDOWN_WAIT};
use cashpilot_desktop_runtime::turn::{HelperLock, WORK_WAIT, WorkTurn};
use cashpilot_desktop_start::helper::{EndSignal, LogEvents, wait_for_the_work, work};
use cashpilot_desktop_start::program::{Answer, OwnProgram};
use cashpilot_desktop_start::unread::UNREAD_FILE;
use serde_json::json;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use support::docker::{FakeDocker, LONG};
use support::*;

const ENGINE: &str = "ENGINE-1";
/// How the name of a helper container of Activity begins.
const PROBE: &str = "cashpilot-activity-probe-";
const DATA: &str = "CASHPILOT_TEST_DATA";
const PORT: &str = "CASHPILOT_TEST_PORT";
/// While this file is there, a step of the helper does not end.
const STUCK: &str = "CASHPILOT_TEST_STUCK";
/// How long nothing may happen. The helper looks for a window each second.
const QUIET: Duration = Duration::from_secs(3);

struct Process {
    child: Child,
    to: ChildStdin,
    lines: Receiver<String>,
}

impl Process {
    /// `who` is `the_helper` or `the_window`.
    fn new(who: &str, docker: &FakeDocker, dir: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", who, "--nocapture"])
            .env(DATA, dir)
            .env(PORT, docker.port.to_string())
            .env(STUCK, stuck(dir))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = std::io::BufReader::new(child.stdout.take().unwrap());
        let (tell, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                // The harness of the tests can have written the start of the line.
                if let Some((_, said)) = line.split_once("@@") {
                    let _ = tell.send(said.to_owned());
                }
            }
        });
        let to = child.stdin.take().unwrap();
        Self { child, to, lines }
    }

    async fn says(&self, what: &str) {
        until(what, || self.lines.try_iter().any(|said| said == what)).await;
    }

    /// What it says before it works.
    async fn until_it_works(&self) -> Vec<String> {
        let all = std::cell::RefCell::new(Vec::new());
        until("works", || {
            all.borrow_mut().extend(self.lines.try_iter());
            all.borrow().iter().any(|said| said == "works")
        })
        .await;
        all.into_inner()
    }

    fn said(&self, what: &str) -> bool {
        self.lines.try_iter().any(|said| said == what)
    }

    async fn ends(&mut self) -> ExitStatus {
        let late = Instant::now() + LONG;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < late, "the process never ended");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// An ordered end, as when the user quits.
    async fn close(mut self) {
        writeln!(self.to, "close").unwrap();
        assert!(self.ends().await.success());
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    #[cfg(unix)]
    fn terminate(&self) {
        let pid = self.child.id().to_string();
        let sent = Command::new("kill").args(["-TERM", &pid]).status();
        assert!(sent.unwrap().success());
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

fn stuck(dir: &Path) -> PathBuf {
    dir.with_extension("stuck")
}

/// The next step of the helper does not end before the file is gone.
fn hold_a_step(dir: &Path) {
    std::fs::write(stuck(dir), "").unwrap();
}

fn let_it_go(dir: &Path) {
    std::fs::remove_file(stuck(dir)).unwrap();
}

/// While this file is there, a new program does not answer.
fn slow(dir: &Path) -> PathBuf {
    dir.with_extension("slow")
}

/// The program file of the helper, as its installation names it.
fn program(dir: &Path) -> PathBuf {
    dir.with_file_name("program")
}

fn given() -> Option<(PathBuf, u16)> {
    let dir = std::env::var_os(DATA)?;
    let port = std::env::var(PORT).unwrap().parse().unwrap();
    Some((PathBuf::from(dir), port))
}

fn each_round(_: &Arc<DesktopApp>, name: &'static str) {
    println!("@@{name}");
    let stuck = PathBuf::from(std::env::var_os(STUCK).unwrap());
    if name == "hold" && stuck.exists() {
        println!("@@stuck");
        while stuck.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Not a test of its own: the helper that [`Process`] starts.
#[test]
fn the_helper() {
    let Some((dir, port)) = given() else { return };
    let signal = EndSignal::listen().unwrap();
    let lock = HelperLock::try_take(&dir).unwrap().unwrap();
    // It does not listen when it is told to end, so nobody may wait for it.
    let ask = {
        let slow = slow(&dir);
        move |_: &AtomicBool| {
            println!("@@asks");
            while slow.exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
            Answer::Works
        }
    };
    let mut program = OwnProgram::with(program(&dir), Duration::ZERO, ask);
    println!("@@waits");
    loop {
        let turn = wait_for_the_work(&dir, &lock, &signal, &mut program).unwrap();
        let mut parts = parts(port, Arc::new(keychain()));
        parts.round = Duration::from_millis(50);
        // A failed first sample must get another tick before the test's deadline.
        parts.usage_every = LONG / 3;
        parts.each_round = each_round;
        parts.activity.next = |_| Duration::from_millis(50);
        println!("@@works");
        work(
            turn,
            parts,
            options(&dir, false),
            Arc::new(LogEvents),
            &signal,
            &mut program,
        )
        .unwrap();
        println!("@@gave way");
    }
}

/// Not a test of its own: the window that [`Process`] starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_window() {
    let Some((dir, port)) = given() else { return };
    println!("@@waits");
    let turn = WorkTurn::for_window(&dir, WORK_WAIT, &|| false).unwrap();
    println!("@@has the turn");
    let mut parts = parts(port, Arc::new(keychain()));
    parts.activity.next = |_| Duration::from_millis(50);
    let app = with_parts(parts);
    let on = tokio::runtime::Handle::current();
    app.desktop.start(options(&dir, false), &on, &turn).unwrap();
    app.desktop.start_for_the_user(&dir).await;
    app.in_order().await;
    for shown in app.notifications().await.unwrap() {
        println!("@@bell {}", shown.message);
    }
    println!("@@works");
    let order = tokio::task::spawn_blocking(|| std::io::stdin().lines().next());
    order.await.unwrap();
    app.close().await;
}

struct Both {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    of_helper: FakeDocker,
    of_window: FakeDocker,
}

impl Both {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // The file that holds a step lies beside the folder.
        let dir = tmp.path().join("app");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(program(&dir), "one").unwrap();
        Self {
            _tmp: tmp,
            dir,
            of_helper: FakeDocker::new(ENGINE),
            of_window: FakeDocker::new(ENGINE),
        }
    }

    fn helper(&self) -> Process {
        Process::new("the_helper", &self.of_helper, &self.dir)
    }

    fn window(&self) -> Process {
        Process::new("the_window", &self.of_window, &self.dir)
    }

    /// The user did that in an earlier start.
    async fn switch_activity_on(&self) {
        let app = start(&FakeDocker::new(ENGINE), &self.dir, false);
        app.in_order().await;
        app.close().await;
        let config = self.dir.join("config.json");
        let saved = std::fs::read(&config).unwrap();
        let mut saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        saved["activityEnabled"] = json!(true);
        std::fs::write(&config, saved.to_string()).unwrap();
    }

    /// Nothing asks `docker` anything for a while.
    async fn quiet(&self, docker: &FakeDocker) {
        let before = docker.requests().len();
        tokio::time::sleep(QUIET).await;
        let after = docker.requests();
        assert_eq!(after.len(), before, "{:?}", &after[before..]);
    }
}

/// The window waits until the last step of the helper has ended. Then only the window works, and
/// after it the helper again.
#[tokio::test]
async fn a_window_takes_over_from_the_helper_and_gives_back() {
    let both = Both::new();
    let helper = both.helper();
    helper.says("hold").await;
    hold_a_step(&both.dir);
    helper.says("stuck").await;
    let window = both.window();
    window.says("waits").await;
    tokio::time::sleep(QUIET).await;
    assert!(!window.said("has the turn"), "a step of the helper runs");
    assert_eq!(both.of_window.requests().len(), 0);
    let_it_go(&both.dir);
    window.says("has the turn").await;
    both.quiet(&both.of_helper).await;
    window.says("works").await;
    helper.says("gave way").await;

    window.close().await;
    helper.says("works").await;
    helper.says("deploys").await;
    both.quiet(&both.of_window).await;
}

/// Both read the traffic of the same container. Each byte is counted once, whoever works, also when
/// the window comes in the middle of a reading of the helper.
#[tokio::test]
async fn the_traffic_is_counted_once_when_the_work_changes_hands() {
    let name = "cashpilot-earner";
    let both = Both::new();
    for docker in [&both.of_helper, &both.of_window] {
        docker.add(name, "earner", "running", json!({}));
    }
    both.of_helper.set_traffic(name, 0, 1_000);
    let helper = both.helper();
    helper.says("usage").await;
    // It stays open. Opened for each look, it would remove the WAL files each time it closes, and
    // a helper that looks at the database in that moment does not start.
    let db = db(&both.dir);
    let traffic = || -> (i64, i64) {
        let all = "SELECT coalesce(sum(tx_bytes), 0), sum(beats) FROM usage_hourly";
        let read = db.query_row(all, [], |r| Ok((r.get(0)?, r.get(1)?)));
        read.unwrap_or_default()
    };
    until("the first reading", || traffic() == (0, 1)).await;

    // The window, and after it the helper again.
    both.of_window.set_traffic(name, 0, 5_000);
    let window = both.window();
    window.says("works").await;
    until("the reading of the window", || traffic() == (4_000, 2)).await;
    // This helper begins a reading that has no end before the next window comes. It reads twice,
    // for the usage and for the table, and the one for the usage can be either.
    both.of_helper.set_traffic(name, 0, 9_000);
    both.of_helper.hold("/stats");
    both.of_helper.hold("/stats?stream");
    window.close().await;
    both.of_helper.arrived("/stats").await;
    both.of_helper.arrived("/stats?stream").await;
    helper.says("usage").await;
    both.of_window.set_traffic(name, 0, 9_500);
    let window = both.window();
    window.says("works").await;
    both.of_helper.let_go("/stats");
    both.of_helper.let_go("/stats?stream");
    until("the reading of the second window", || {
        traffic() == (8_500, 3)
    })
    .await;
    both.quiet(&both.of_helper).await;
    assert_eq!(traffic(), (8_500, 3));
    // The same container sent another 500 bytes since the window read its counter.
    both.of_helper.set_traffic(name, 0, 10_000);
    window.close().await;
    helper.says("usage").await;
    let deadline = Instant::now() + LONG;
    loop {
        let (bytes, beats) = traffic();
        if beats >= 4 && bytes > 8_500 {
            assert_eq!(bytes, 9_000);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the helper did not resume counting: {bytes} bytes, {beats} beats"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// The helper settles a deploy that did not finish, and that happens only once. Nobody reads the
/// helper, so the next window says it, and the one after that does not.
#[tokio::test]
async fn what_the_helper_did_once_is_told_by_the_next_window() {
    let both = Both::new();
    let (name, aside) = ("cashpilot-other", "cashpilot-other-replaced");
    let docker = &both.of_helper;
    docker.add(aside, "other", "exited", made_by("attempt-0"));
    let note = json!({
        "service": "other", "old": format!("id-{aside}"), "oldAttempt": "attempt-0",
        "startedAt": "2026-12-25T00:00:00Z", "attempt": "attempt-1",
    });
    write_note(&both.dir, ENGINE, name, note);
    let mut helper = both.helper();
    helper.says("deploys").await;
    until("the end of the deploy", || {
        docker.names().contains_key(name)
    })
    .await;
    let kept = both.dir.join(UNREAD_FILE);
    until("the kept text", || kept.exists()).await;

    for times in [1, 0] {
        let window = both.window();
        let about = |said: &String| said.starts_with("bell ") && said.contains(name);
        assert_eq!(
            window
                .until_it_works()
                .await
                .iter()
                .filter(|s| about(s))
                .count(),
            times
        );
        assert!(!kept.exists());
        window.close().await;
        // Only the windows are looked at.
        helper.kill();
    }
}

/// The user closes the window before it shows what the helper kept. The next window shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_window_that_closes_at_once_leaves_the_kept_texts() {
    let both = Both::new();
    let kept = both.dir.join(UNREAD_FILE);
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::write(&kept, r#"["undone by the helper"]"#).unwrap();
    let closed = put_together(both.of_window.port);
    closed.desktop.app.shutdown().unwrap();
    closed.desktop.start_for_the_user(&both.dir).await;
    let left = std::fs::read_to_string(&kept).expect("the text is gone, and nobody read it");
    assert!(left.contains("undone by the helper"));

    let app = start(&both.of_window, &both.dir, false);
    app.desktop.start_for_the_user(&both.dir).await;
    let bell = app.notifications().await.unwrap();
    assert!(
        bell.iter()
            .any(|n| n.message.contains("undone by the helper"))
    );
    assert!(!kept.exists());
    app.close().await;
}

/// A helper that starts beside a window opens nothing. A window that is killed hard keeps
/// nothing, so the helper goes on.
#[tokio::test]
async fn a_helper_beside_a_window_waits_for_its_end() {
    let both = Both::new();
    let mut window = both.window();
    window.says("works").await;
    let helper = both.helper();
    helper.says("waits").await;
    both.quiet(&both.of_helper).await;
    assert!(!helper.said("works"));
    window.kill();
    helper.says("works").await;
    helper.says("deploys").await;
}

/// Whoever is first, the window works in the end and the helper does not.
#[tokio::test]
async fn both_at_the_same_moment_are_one_after_the_other() {
    for helper_first in [true, false, true, false] {
        let both = Both::new();
        let (helper, window);
        if helper_first {
            helper = both.helper();
            window = both.window();
        } else {
            window = both.window();
            helper = both.helper();
        }
        window.says("works").await;
        both.quiet(&both.of_helper).await;
        window.close().await;
        helper.says("works").await;
    }
}

/// Activity and the usage run side by side in the process that works, and only there. The window
/// comes while Docker answers neither of them: both end within the limit, and the helper takes its
/// probe container with it.
#[tokio::test]
async fn activity_and_usage_go_with_the_work_and_leave_no_probe() {
    let both = Both::new();
    both.switch_activity_on().await;
    for docker in [&both.of_helper, &both.of_window] {
        docker.add("cashpilot-earner", "earner", "running", json!({}));
        docker.set_traffic("cashpilot-earner", 0, 1_000);
    }
    let probes = |docker: &FakeDocker| {
        let all = docker.names().into_keys();
        all.filter(|n| n.starts_with(PROBE)).count()
    };
    const WAIT: &str = "of a probe: /wait?";
    both.of_helper.hold(WAIT);
    // One is for the usage and one for the table.
    both.of_helper.hold("/stats");
    both.of_helper.hold("/stats?stream");
    let helper = both.helper();
    both.of_helper.arrived(WAIT).await;
    both.of_helper.arrived("/stats").await;
    both.of_helper.arrived("/stats?stream").await;
    assert_eq!(probes(&both.of_helper), 1);
    let window = both.window();
    window.says("waits").await;
    let began = Instant::now();
    window.says("has the turn").await;
    let took = began.elapsed();
    println!("the window had the turn after {took:?}");
    assert!(took < SHUTDOWN_WAIT / 2, "{took:?}");
    assert_eq!(probes(&both.of_helper), 0, "the helper left its probe");
    helper.says("gave way").await;
    let done = both.of_helper.times(PROBE);
    both.of_window.wait_for(PROBE).await;
    until("the usage in the window", || {
        both.of_window.times("/stats") >= 2
    })
    .await;
    window.says("works").await;
    both.quiet(&both.of_helper).await;
    assert_eq!(both.of_helper.times(PROBE), done);
    window.close().await;
    assert_eq!(probes(&both.of_window), 0, "the window left its probe");
}

/// Docker takes the connection and never answers, in the middle of a round that has a probe. The
/// helper gives way by itself. The check of the filter, which this helper does all the time, can
/// wait 5 seconds for Docker. Activity takes less, see `tests/activity.rs`.
#[tokio::test]
async fn a_docker_that_hangs_in_a_round_does_not_keep_the_window_out() {
    let both = Both::new();
    both.switch_activity_on().await;
    for docker in [&both.of_helper, &both.of_window] {
        docker.add("cashpilot-earner", "earner", "running", json!({}));
    }
    const WAIT: &str = "of a probe: /wait?";
    both.of_helper.hold(WAIT);
    let helper = both.helper();
    both.of_helper.arrived(WAIT).await;
    both.of_helper.hang();
    let window = both.window();
    window.says("waits").await;
    let began = Instant::now();
    window.says("has the turn").await;
    let took = began.elapsed();
    println!("the window had the turn after {took:?}");
    assert!(took < Duration::from_secs(8), "{took:?}");
    helper.says("gave way").await;
    window.says("works").await;
    window.close().await;
}

/// A step that never ends does not keep the window out: the helper ends itself.
#[tokio::test]
async fn a_helper_with_a_step_that_hangs_ends_itself() {
    let both = Both::new();
    let mut helper = both.helper();
    helper.says("hold").await;
    hold_a_step(&both.dir);
    helper.says("stuck").await;
    let window = both.window();
    window.says("waits").await;
    let began = Instant::now();
    assert_eq!(helper.ends().await.code(), Some(1));
    // A look, and the time of a whole stop, are 15 seconds.
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "{:?}",
        began.elapsed()
    );
    window.says("works").await;
}

/// After an update the helper ends, but not in the middle of a step, and it leaves the work free.
#[tokio::test]
async fn a_replaced_helper_ends_after_its_step() {
    let both = Both::new();
    let mut helper = both.helper();
    helper.says("hold").await;
    hold_a_step(&both.dir);
    helper.says("stuck").await;
    std::fs::write(program(&both.dir), "the new one").unwrap();
    // Longer than a stop waits for a step, so one that began too early would cut this one off.
    tokio::time::sleep(SHUTDOWN_WAIT + QUIET * 2).await;
    assert!(helper.child.try_wait().unwrap().is_none(), "a step runs");
    let_it_go(&both.dir);
    assert_eq!(helper.ends().await.code(), Some(1));
    assert!(!both.dir.join("data/cashpilot-desktop.db-wal").exists());

    // Beside a window it does nothing, and ends as well.
    let window = both.window();
    window.says("works").await;
    let mut helper = both.helper();
    helper.says("waits").await;
    std::fs::write(program(&both.dir), "a third one").unwrap();
    assert_eq!(helper.ends().await.code(), Some(1));
}

/// A new program that takes long to answer holds neither a window nor the stop of the system.
#[tokio::test]
async fn nobody_waits_for_the_answer_of_a_new_program() {
    let both = Both::new();
    std::fs::write(slow(&both.dir), "").unwrap();
    let mut helper = both.helper();
    helper.says("deploys").await;
    std::fs::write(program(&both.dir), "the new one").unwrap();
    helper.says("asks").await;
    let window = both.window();
    window.says("works").await;
    helper.says("gave way").await;
    window.close().await;
    helper.says("works").await;
    assert!(helper.child.try_wait().unwrap().is_none());
    #[cfg(unix)]
    {
        helper.says("deploys").await;
        helper.terminate();
        assert_eq!(helper.ends().await.code(), Some(0));
    }
}

/// A step that begins while the new program is asked is not cut off by its answer.
#[tokio::test]
async fn a_step_that_begins_during_the_question_ends_first() {
    let both = Both::new();
    std::fs::write(slow(&both.dir), "").unwrap();
    let mut helper = both.helper();
    helper.says("deploys").await;
    std::fs::write(program(&both.dir), "the new one").unwrap();
    helper.says("asks").await;
    hold_a_step(&both.dir);
    helper.says("stuck").await;
    std::fs::remove_file(slow(&both.dir)).unwrap();
    // Longer than a stop waits for a step.
    tokio::time::sleep(SHUTDOWN_WAIT + QUIET * 2).await;
    assert!(helper.child.try_wait().unwrap().is_none(), "a step runs");
    let_it_go(&both.dir);
    assert_eq!(helper.ends().await.code(), Some(1));
}

/// The stop of the system waits for the step that runs, and a helper that waits ends at once.
#[cfg(unix)]
#[tokio::test]
async fn a_signal_ends_the_helper_in_order() {
    let both = Both::new();
    let mut helper = both.helper();
    helper.says("hold").await;
    hold_a_step(&both.dir);
    helper.says("stuck").await;
    helper.terminate();
    tokio::time::sleep(QUIET).await;
    assert!(helper.child.try_wait().unwrap().is_none(), "a step runs");
    let_it_go(&both.dir);
    assert_eq!(helper.ends().await.code(), Some(0));
    assert!(!both.dir.join("data/cashpilot-desktop.db-wal").exists());

    let window = both.window();
    window.says("works").await;
    // It worked before in another process. Now it waits beside the window.
    let mut helper = both.helper();
    helper.says("waits").await;
    helper.terminate();
    assert_eq!(helper.ends().await.code(), Some(0));
}

/// The helper worked and gave way, so it has the handler of a signal already.
#[cfg(unix)]
#[tokio::test]
async fn a_signal_ends_a_helper_that_gave_way() {
    let both = Both::new();
    let mut helper = both.helper();
    helper.says("deploys").await;
    let window = both.window();
    window.says("works").await;
    helper.says("gave way").await;
    helper.terminate();
    assert_eq!(helper.ends().await.code(), Some(0));
}
