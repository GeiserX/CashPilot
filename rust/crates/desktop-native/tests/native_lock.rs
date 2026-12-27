//! Changes of one native service from two real Desktop processes. The second process is
//! this test binary, started again as [`peer`]. It answers one line for each command, so
//! no test guesses with a sleep how far the other process is.
//!
//! The earners are shell scripts, so these tests run on Unix only. The lock itself is
//! tested on every system in `desktop-runtime/tests/service_lock.rs`.
#![cfg(unix)]

use cashpilot_desktop_app::BoxFuture;
use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
use cashpilot_desktop_native::native::{
    Downloader, NativeBinary, NativeDeploySpec, NativeError, NativeProvider, NativeService, Stats,
    go_os_arch, os_stats,
};
use cashpilot_desktop_runtime::crypto::NativeRegistryEntry;
use cashpilot_desktop_runtime::native_registry::update_entry;
use cashpilot_desktop_runtime::process_probe::{LiveProcessProbe, probe_pid, signal_verified_pid};
use cashpilot_desktop_runtime::service_lock::{ServiceLock, ServiceLocks};
use cashpilot_desktop_runtime::uninstall::{
    LiveUninstallHooks, ProcessIdentity, ProcessProbe, remove_native_earners_with_hooks,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PEER: &str = "CASHPILOT_NATIVE_PEER";
/// Set when the children of the second process end before it can identify them.
const UNIDENTIFIED: &str = "CASHPILOT_NATIVE_PEER_UNIDENTIFIED";
/// Longer than any wait that works, so only a wait that never ends reaches it.
const LONG: Duration = Duration::from_secs(30);

struct Peer {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Peer {
    fn start(app_dir: &Path) -> Self {
        Self::start_with(app_dir, &[])
    }

    fn start_with(app_dir: &Path, env: &[(&str, &str)]) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "peer", "--nocapture"])
            .env(PEER, app_dir)
            .envs(env.iter().copied())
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
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer() {
    let Some(app_dir) = std::env::var_os(PEER) else {
        return;
    };
    let app = App::with(Path::new(&app_dir), |native| {
        if std::env::var_os(UNIDENTIFIED).is_some() {
            unidentified(native);
        }
    });
    let mut held: Option<Arc<ServiceLock>> = None;
    let mut list = None;
    // Waiting for a command takes a thread of its own, so it never holds up a supervisor.
    let (commands, mut next) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            commands.send(line.unwrap()).unwrap();
        }
    });
    while let Some(line) = next.recv().await {
        let words: Vec<&str> = line.split(' ').collect();
        let result = match words[..] {
            ["lock"] => {
                held = Some(app.lock().await);
                Ok(())
            }
            // Answers once someone waits for the lock this process holds.
            ["waited-for"] => {
                until(|| held.as_ref().unwrap().someone_waits()).await;
                Ok(())
            }
            ["unlock"] => {
                drop(held.take().unwrap());
                Ok(())
            }
            // One change under the lock this process already holds.
            ["held", change] => app.change(held.as_ref().unwrap(), change).await,
            // Changes as a person makes them, each with its own wait for the lock.
            ["user", change, rounds] => {
                let mut result = Ok(());
                for _ in 0..rounds.parse().unwrap() {
                    result = app.change(&app.lock().await, change).await;
                    if result.is_err() {
                        break;
                    }
                }
                result
            }
            // Hold the native list with the plain system call.
            ["list-lock"] => {
                list = Some(lock_list(Path::new(&app_dir)));
                Ok(())
            }
            ["list-unlock"] => {
                drop(list.take().unwrap());
                Ok(())
            }
            _ => panic!("unknown command {line:?}"),
        };
        let answer = result.map_or_else(|e| format!("error: {e}"), |()| "ok".to_owned());
        // The test harness writes to the same line, so begin a new one.
        println!("\n@@{answer}");
    }
    // Nobody reads the summary of the test harness any more.
    std::process::exit(0);
}

/// Each child looks as if it ended before it could be identified.
fn unidentified(native: &mut NativeProvider) {
    native.set_identity_fn(|_| None);
    native.set_probe_fn(|_| ProcessProbe::NotFound);
}

fn lock_list(app_dir: &Path) -> LockedList {
    let dir = app_dir.join("data").join("locks");
    fs::create_dir_all(&dir).unwrap();
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("_native-list.lock"))
        .unwrap();
    file.lock().unwrap();
    LockedList(file)
}

/// Closing the file is not enough: a process that another test starts at that moment has it
/// open too, until it runs its own program.
struct LockedList(File);

impl Drop for LockedList {
    fn drop(&mut self) {
        self.0.unlock().unwrap();
    }
}

#[track_caller]
fn until(mut done: impl FnMut() -> bool) -> impl Future<Output = ()> {
    let line = std::panic::Location::caller().line();
    async move {
        let started = Instant::now();
        while !done() {
            let waited = started.elapsed();
            assert!(waited < LONG, "line {line}: nothing happened in {LONG:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// The shell of [`earner`].
const SHELL: &str = if cfg!(target_os = "macos") {
    "/bin/bash"
} else {
    "/bin/sh"
};

/// An earner that notes each start and end in its folder. It crashes once `crash` is
/// there. The version `stubborn` ignores SIGTERM. It ends by itself after a while, so a failed
/// test leaves no process behind.
///
/// Two at once leave `overlap`. Each one keeps the pipe `alive` of the app folder open for its
/// whole life, and the system empties that pipe when the last one that has it open ends, also
/// after a kill. Each one writes its number twice, in one write, and then reads one line: that
/// is its own number, unless another one still runs. Its second line stays for the next one.
/// No helper keeps the pipe, but a new one has it until it closes it, also when its shell is
/// killed just then. So the number of a program that is gone is skipped.
///
/// `running-<its number>` is for [`App::runs`]. A killed shell cannot remove its own, so the
/// next one that is alone does.
///
/// The shell makes every file of the service folder itself. A helper like `mkdir` would write
/// into the folder while a removal deletes it.
fn earner(version: &str) -> Vec<u8> {
    let on_term = match version {
        "stubborn" => "",
        _ => r#"rm "$d/running-$$" 9>&-; exit 0"#,
    };
    format!(
        r#"#!{SHELL}
d="${{0%/*}}"
app="${{d%/native/*}}"
trap '{on_term}' TERM
if [ ! -p "$app/alive" ]; then mkfifo "$app/alive" 2>/dev/null; fi
exec 9<> "$app/alive"
printf '%s\n%s\n' $$ $$ >&9
read -r first <&9
while [ "$first" != $$ ] && ! kill -0 "$first" 2>/dev/null; do read -r first <&9; done
echo > "$d/running-$$"
if [ "$first" = $$ ]; then
  for file in "$d"/running-*; do
    if [ "${{file##*-}}" != $$ ]; then rm -f "$file" 9>&-; fi
  done
else
  echo >> "$d/overlap"
fi
echo {version} >> "$d/starts"
i=0
while [ $i -lt 1200 ]; do
  if [ -e "$d/crash" ]; then rm "$d/crash" "$d/running-$$" 9>&-; exit 3; fi
  sleep 0.05 9>&-; i=$((i+1))
done
"#
    )
    .into_bytes()
}

/// Serves `https://x/<version>`. While `<app folder>/hold-<version>` is there, the
/// download of it does not end.
struct Downloads(PathBuf);

impl Downloader for Downloads {
    fn get<'a>(&'a self, url: &'a str, _max: u64) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
        Box::pin(async move {
            let version = url.rsplit('/').next().unwrap();
            fs::write(self.0.join("downloading"), version).unwrap();
            let hold = self.0.join(format!("hold-{version}"));
            until(|| !hold.exists()).await;
            Ok((200, earner(version)))
        })
    }
}

type Events = Arc<Mutex<Vec<(String, String)>>>;

struct App {
    dir: PathBuf,
    native: Arc<NativeProvider>,
    events: Events,
}

impl App {
    fn new(dir: &Path) -> Self {
        Self::with(dir, |_| {})
    }

    fn with(dir: &Path, set: impl FnOnce(&mut NativeProvider)) -> Self {
        let downloads = Arc::new(Downloads(dir.to_owned()));
        let mut native = NativeProvider::new(
            dir,
            Arc::new(cashpilot_desktop_app::FakeDirectStart::default()),
            Arc::new(HostFirewall(NoWindowsFirewall)),
            downloads,
        );
        native.backoff_min = Duration::from_millis(20);
        native.backoff_max = Duration::from_millis(40);
        set(&mut native);
        let events = Events::default();
        let sink = Arc::clone(&events);
        native.set_event_recorder(move |_, event, detail| {
            sink.lock().unwrap().push((event.into(), detail.into()));
        });
        Self {
            dir: dir.to_owned(),
            native: Arc::new(native),
            events,
        }
    }

    async fn lock(&self) -> Arc<ServiceLock> {
        self.native
            .lock_for_change("demo", "Demo", 5)
            .await
            .unwrap()
    }

    /// `start`, `stop`, `restart`, `remove`, or a version to deploy.
    async fn change(&self, held: &Arc<ServiceLock>, change: &str) -> Result<(), NativeError> {
        match change {
            "start" => self.native.start(held, "demo").await,
            "stop" => self.native.stop(held, "demo", 5).await,
            "restart" => self.native.restart(held, "demo", 5).await,
            "remove" => self.native.remove(held, "demo", 5).await,
            version => self
                .native
                .deploy(held, &spec(version), None)
                .await
                .map(drop),
        }
    }

    /// Deploys the first version and waits until it runs.
    async fn deploy_first(&self) {
        self.change(&self.lock().await, "v1").await.unwrap();
        until(|| self.starts() == ["v1"]).await;
    }

    async fn crash(&self) {
        fs::write(self.folder().join("crash"), "").unwrap();
        until(|| self.count("process_error") == 1).await;
    }

    fn folder(&self) -> PathBuf {
        self.dir.join("native").join("demo")
    }

    /// Whether a program of the service runs. The file of one that was killed does not count.
    fn runs(&self) -> bool {
        let app = self.dir.file_name().unwrap().to_str().unwrap();
        fs::read_dir(self.folder()).unwrap().any(|file| {
            let name = file.unwrap().file_name().into_string().unwrap();
            name.strip_prefix("running-").is_some_and(|pid| {
                let ps = ["-ww", "-o", "command=", "-p", pid];
                let found = Command::new("ps").args(ps).output().unwrap();
                String::from_utf8_lossy(&found.stdout).contains(&format!("{app}/native/demo/"))
            })
        })
    }

    fn starts(&self) -> Vec<String> {
        let starts = fs::read_to_string(self.folder().join("starts")).unwrap_or_default();
        starts.lines().map(str::to_owned).collect()
    }

    fn entry(&self) -> Option<NativeRegistryEntry> {
        self.native.read_registry().unwrap().entries.remove("demo")
    }

    fn count(&self, event: &str) -> usize {
        let events = self.events.lock().unwrap();
        events.iter().filter(|(name, _)| name == event).count()
    }
}

fn spec(version: &str) -> NativeDeploySpec {
    let (os, arch) = go_os_arch();
    NativeDeploySpec {
        slug: "demo".into(),
        service: NativeService {
            name: "Demo".into(),
            binaries: vec![NativeBinary {
                os: os.into(),
                arch: arch.into(),
                url: format!("https://x/{version}"),
                sha256: hex::encode(Sha256::digest(earner(version))),
                archive: "none".into(),
                bin: "earner".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
        env: BTreeMap::new(),
        ..Default::default()
    }
}

fn is_alive(pid: i32) -> bool {
    pid > 0 && os_stats(pid).alive
}

/// Long enough for many restarts, had there been one to make.
async fn time_for_a_restart() {
    tokio::time::sleep(Duration::from_secs(1)).await;
}

/// The service crashes, and the other process changes it while the restart waits.
async fn crash_during(change: &str) -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("lock"), "ok");
    app.crash().await;
    assert_eq!(other.ask("waited-for"), "ok");
    assert_eq!(app.starts(), ["v1"], "restarted during another change");
    assert_eq!(other.ask(&format!("held {change}")), "ok");
    assert_eq!(other.ask("unlock"), "ok");
    time_for_a_restart().await;
    assert_eq!(app.count("restarted"), 0, "after {change}");
    // The supervisor has gone and does not hold the service.
    drop(app.lock().await);
    if change != "stop" && change != "remove" {
        // A new program can take a while until it runs.
        until(|| app.starts().iter().any(|version| version == change)).await;
        assert_eq!(other.ask("user stop 1"), "ok");
    }
    (dir, app)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_after_a_crash_respects_a_stop_it_waited_for() {
    let (_dir, app) = crash_during("stop").await;
    assert_eq!(app.starts(), ["v1"]);
    let entry = app.entry().unwrap();
    assert_eq!((entry.desired.as_str(), entry.pid), ("stopped", 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_after_a_crash_respects_a_removal_it_waited_for() {
    let (_dir, app) = crash_during("remove").await;
    assert!(app.entry().is_none());
    assert!(!app.folder().exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_after_a_crash_respects_an_update_it_waited_for() {
    let (_dir, app) = crash_during("v2").await;
    assert_eq!(app.starts(), ["v1", "v2"], "the old version ran again");
    assert!(!app.folder().join("overlap").exists());
}

/// A deploy that is cancelled when its download is over stops and starts nothing, and the version
/// from before can start again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_deploy_leaves_the_old_program_alone() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let before = app.entry().unwrap();
    let held = app.lock().await;
    let next = spec("v2");
    let late = |text: String| {
        if text.starts_with("Verified") {
            next.cancel.cancel();
        }
    };
    let done = app.native.deploy(&held, &next, Some(&late)).await;
    assert!(matches!(done, Err(NativeError::StopRequested)), "{done:?}");
    assert!(app.entry().unwrap() == before && is_alive(before.pid));
    app.change(&held, "restart").await.unwrap();
    until(|| app.starts().len() == 2).await;
    assert_eq!(app.starts(), ["v1", "v1"]);
    app.change(&held, "stop").await.unwrap();
}

/// Without another change the wait ends with the restart, also when the other process dies.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_after_a_crash_goes_on_when_the_holder_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("lock"), "ok");
    app.crash().await;
    assert_eq!(other.ask("waited-for"), "ok");
    other.child.kill().unwrap();
    until(|| app.starts() == ["v1", "v1"]).await;
    until(|| app.count("restarted") == 1).await;
    app.change(&app.lock().await, "stop").await.unwrap();
}

/// An update put its new files in place and failed after that, so the entry is still the
/// old one. The new files do not run under the old arguments.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_after_a_crash_never_runs_the_files_of_an_unfinished_update() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let held = app.lock().await;
    app.crash().await;
    until(|| held.someone_waits()).await;
    let folder = app.folder();
    fs::write(folder.join("earner"), earner("v2")).unwrap();
    fs::write(
        folder.join(".verified-sha256"),
        hex::encode(Sha256::digest(earner("v2"))),
    )
    .unwrap();
    drop(held);
    time_for_a_restart().await;
    let starts = app.starts();
    app.change(&app.lock().await, "stop").await.unwrap();
    assert_eq!(starts, ["v1"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lock_that_does_not_work_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let entry = app.entry();
    let lock_file = app.native.locks().path("demo");
    fs::remove_file(&lock_file).unwrap();
    fs::create_dir(&lock_file).unwrap();
    app.crash().await;
    time_for_a_restart().await;
    assert_eq!(app.starts(), ["v1"], "started without the lock");
    assert_eq!(app.count("restart_error"), 1, "said once, not at every try");
    assert!(app.entry() == entry);
    let refused = app.native.lock_for_change("demo", "Demo", 5).await;
    let text = refused.unwrap_err().to_string();
    let expected = "CashPilotClub cannot make sure that nothing else is changing Demo, so nothing was changed: ";
    assert!(text.starts_with(expected), "{text}");

    // It is no reason to give up: once the lock works, the service comes back.
    fs::remove_dir(&lock_file).unwrap();
    until(|| app.starts() == ["v1", "v1"]).await;
    app.change(&app.lock().await, "stop").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_processes_change_one_service_in_turns() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let mut other = Peer::start(dir.path());
    other.send("user restart 6");
    for version in ["v2", "v3", "v2", "v3", "v2", "v3"] {
        app.change(&app.lock().await, version).await.unwrap();
    }
    assert_eq!(other.answer(), "ok");
    let entry = app.entry().unwrap();
    until(|| app.starts().last().map(String::as_str) == Some("v3")).await;
    assert!(is_alive(entry.pid), "the list names a process that is gone");
    assert!(entry.url.ends_with("v3"));
    assert_eq!(other.ask("user stop 1"), "ok");
    until(|| !is_alive(entry.pid)).await;
    until(|| !app.runs()).await;
    assert!(
        !app.folder().join("overlap").exists(),
        "two processes of one service ran at once"
    );
}

/// What the tests here rely on: [`earner`] leaves `overlap` when two run at once, and only then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_two_programs_that_run_leave_an_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("native/demo");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("earner"), earner("v1")).unwrap();
    let overlap = folder.join("overlap");
    let starts = || fs::read_to_string(folder.join("starts")).unwrap_or_default();
    let start = async || {
        let before = starts().len();
        let child = Command::new(SHELL).arg(folder.join("earner")).spawn();
        until(|| starts().len() > before).await;
        child.unwrap()
    };
    let kill = |mut child: Child| {
        child.kill().unwrap();
        child.wait().unwrap();
    };

    // The first one was killed, so its file stays. Another program has the number of a third.
    let first = start().await;
    let left = folder.join(format!("running-{}", first.id()));
    kill(first);
    assert!(left.exists());
    let reused = folder.join(format!("running-{}", std::process::id()));
    fs::write(&reused, "").unwrap();
    let second = start().await;
    assert!(!overlap.exists(), "a program that is gone counts");
    assert!(!left.exists() && !reused.exists());

    // The second one ends as soon as the third one is there, so nobody finds it afterwards.
    let before = starts().len();
    let third = Command::new(SHELL).arg(folder.join("earner")).spawn();
    let third = third.unwrap();
    let running = folder.join(format!("running-{}", third.id()));
    let started = Instant::now();
    while !running.exists() && started.elapsed() < LONG {
        std::hint::spin_loop();
    }
    kill(second);
    until(|| starts().len() > before).await;
    kill(third);
    assert!(overlap.exists(), "two at once were not seen");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_goes_on_when_the_holder_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let pid = app.entry().unwrap().pid;
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("lock"), "ok");
    let stop = async { app.change(&app.lock().await, "stop").await };
    let kill = async {
        assert_eq!(other.ask("waited-for"), "ok");
        assert!(is_alive(pid), "stopped during another change");
        other.child.kill().unwrap();
    };
    let (stopped, ()) = tokio::join!(stop, kill);
    stopped.unwrap();
    assert!(!is_alive(pid));
    assert_eq!(app.entry().unwrap().desired, "stopped");
}

/// The other process has started the service again after our child crashed. A stop here
/// ends that process, not only the child that is already gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_ends_what_another_process_started() {
    let dir = tempfile::tempdir().unwrap();
    // The restart is still far away when the stop comes.
    let app = App::with(dir.path(), |native| native.backoff_min = LONG);
    for change in ["stop", "v2", "remove"] {
        let _ = fs::remove_dir_all(app.folder());
        app.events.lock().unwrap().clear();
        app.deploy_first().await;
        app.crash().await;
        let mut other = Peer::start(dir.path());
        assert_eq!(other.ask("user start 1"), "ok");
        let theirs = app.entry().unwrap().pid;
        assert!(is_alive(theirs));
        app.change(&app.lock().await, change).await.unwrap();
        until(|| !is_alive(theirs)).await;
        if change == "v2" {
            app.change(&app.lock().await, "remove").await.unwrap();
        }
    }
}

/// A process that this test starts and the list names, as if another window had started it.
struct Named(Child);

impl Named {
    /// `identified` records its path and start time too.
    async fn start(app: &App, script: &str, identified: bool) -> Self {
        let mut child = Command::new("/bin/bash")
            .args(["-c", &format!("{script}; echo ready; read -r _")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        let pid = child.id() as i32;
        let (exe, created) = match probe_pid(pid) {
            _ if !identified => (String::new(), 0),
            LiveProcessProbe::Alive(id) => (id.exe_path, id.create_time_ms),
            other => panic!("the new process shows no identity: {other:?}"),
        };
        update_entry(&*app.lock().await, |entry| {
            let entry = entry.as_mut().unwrap();
            entry.pid = pid;
            entry.exe_path = exe;
            entry.create_time = created;
            entry.desired = "running".into();
            // Linux marks of the process before.
            for mark in ["bootId", "startTicks"] {
                entry.extra.remove(mark);
            }
        })
        .unwrap();
        Self(child)
    }

    fn runs(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Named {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A service that is installed and does not run.
async fn installed(dir: &Path, set: impl FnOnce(&mut NativeProvider)) -> App {
    let app = App::with(dir, set);
    app.deploy_first().await;
    app.change(&app.lock().await, "stop").await.unwrap();
    app
}

fn assert_not_confirmed(done: Result<(), NativeError>) {
    let text = done.unwrap_err().to_string();
    assert!(
        text.contains(" has stopped. It may still be running."),
        "{text}"
    );
}

/// The list holds only a process number, and another program can have it by now.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_without_a_recorded_identity_gets_no_signal() {
    let dir = tempfile::tempdir().unwrap();
    let app = installed(dir.path(), |_| {}).await;
    let mut stranger = Named::start(&app, ":", false).await;
    let before = app.entry();
    for change in ["v2", "remove", "start", "restart", "stop"] {
        assert!(app.entry() == before, "before {change}");
        let done = app.change(&app.lock().await, change).await;
        assert!(stranger.runs(), "{change} ended a stranger");
        assert_not_confirmed(done);
        assert!(app.folder().join("earner").exists());
    }
    assert_eq!(app.starts(), ["v1"]);
    let entry = app.entry().unwrap();
    assert_eq!(
        (entry.desired.as_str(), entry.pid),
        ("stopped", stranger.0.id() as i32)
    );
    // Once it has gone, nothing is in the way.
    drop(stranger);
    app.change(&app.lock().await, "stop").await.unwrap();
    assert_eq!(app.entry().unwrap().pid, 0);
}

/// A child of this process needs no such proof.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn our_own_child_is_changed_without_a_recorded_identity() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::with(dir.path(), |native| native.set_identity_fn(|_| None));
    app.deploy_first().await;
    assert_eq!(app.entry().unwrap().create_time, 0);
    for change in ["v2", "restart", "stop", "start", "remove"] {
        let before = app.entry().unwrap().pid;
        app.change(&app.lock().await, change).await.unwrap();
        assert!(!is_alive(before), "{change}");
    }
}

/// Our child ends by itself while a signal for it is on its way. Its number stays its own
/// until that signal is sent, because nobody has waited for the child before that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_signal_is_sent_after_our_own_child_was_waited_for() {
    // At the first signal, and at the kill after the time the service gets.
    for at_kill in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let crash = dir.path().join("native/demo/crash");
        let signals = Arc::new(Mutex::new(Vec::new()));
        let sent = Arc::clone(&signals);
        let app = App::with(dir.path(), |native| {
            native.set_signal_fn(move |pid, kill| {
                let mut free = false;
                if kill == at_kill {
                    fs::write(&crash, "").unwrap();
                    let started = Instant::now();
                    while !free && started.elapsed() < Duration::from_secs(2) {
                        std::thread::sleep(Duration::from_millis(5));
                        free = !is_alive(pid as i32);
                    }
                }
                sent.lock().unwrap().push((kill, free));
                Ok(())
            });
        });
        app.deploy_first().await;
        let held = app.lock().await;
        app.native.stop(&held, "demo", 1).await.unwrap();
        let expected = [(false, false), (true, false)];
        let expected = &expected[..if at_kill { 2 } else { 1 }];
        assert_eq!(
            *signals.lock().unwrap(),
            expected,
            "(kill, its number was free)"
        );
        assert_eq!(app.entry().unwrap().pid, 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn our_own_child_is_killed_after_the_time_of_its_service() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.change(&app.lock().await, "stubborn").await.unwrap();
    until(|| app.starts() == ["stubborn"]).await;
    let pid = app.entry().unwrap().pid;
    let held = app.lock().await;
    let started = Instant::now();
    app.native.stop(&held, "demo", 2).await.unwrap();
    let took = started.elapsed();
    assert!(!is_alive(pid));
    assert!(took >= Duration::from_secs(2), "{took:?}");
    assert!(took < Duration::from_secs(12), "{took:?}");
}

/// The app is gone before its child has ended. The list still names the child, so the next
/// stop ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_that_ends_with_its_app_can_be_made_again() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("user stubborn 1"), "ok");
    until(|| app.starts() == ["stubborn"]).await;
    let before = app.entry();
    let pid = before.as_ref().unwrap().pid;
    other.send("user stop 1");
    until(|| app.native.locks().try_lock("demo").is_err()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(other);
    assert!(is_alive(pid));
    assert!(app.entry() == before);
    let held = app.lock().await;
    app.native.stop(&held, "demo", 1).await.unwrap();
    until(|| !is_alive(pid)).await;
    assert_eq!(app.entry().unwrap().pid, 0);
}

/// The task that owns our child is gone. A change does not wait for it, and it ends a child
/// that is still there as the process of any other window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_does_not_wait_for_a_supervisor_that_is_gone() {
    for change in ["stop", "v2", "remove"] {
        let dir = tempfile::tempdir().unwrap();
        let app = App::with(dir.path(), |native| {
            let gone = AtomicBool::new(false);
            native.set_signal_fn(move |pid, kill| {
                assert!(
                    gone.swap(true, Ordering::SeqCst),
                    "the supervisor ends here"
                );
                cashpilot_desktop_native::native::os_signal(pid, kill)
            });
        });
        app.deploy_first().await;
        let pid = app.entry().unwrap().pid;
        let held = app.lock().await;
        let done = tokio::time::timeout(LONG, app.change(&held, change)).await;
        done.expect("it still waits").unwrap();
        until(|| !is_alive(pid)).await;
        assert!(!app.folder().join("overlap").exists());
        if change == "v2" {
            app.change(&held, "stop").await.unwrap();
        }
    }
}

/// Another window could not confirm its stop of our child and saved only the wish.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_takes_back_a_stop_that_was_not_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let before = app.entry();
    let held = app.lock().await;
    update_entry(&held, |entry| {
        entry.as_mut().unwrap().desired = "stopped".into()
    })
    .unwrap();
    app.change(&held, "start").await.unwrap();
    assert!(app.entry() == before);
    app.change(&held, "stop").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_that_ended_unidentified_leaves_no_number_in_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::with(dir.path(), unidentified);
    app.deploy_first().await;
    assert_eq!(app.entry().unwrap().pid, 0);
    app.change(&app.lock().await, "stop").await.unwrap();
}

/// Both starts left neither a number nor a start time in the list. The older supervisor must
/// still see that the entry is not its own, also when the arguments are the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_after_a_crash_never_takes_a_newer_unidentified_start_for_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::with(dir.path(), unidentified);
    app.deploy_first().await;
    let mut other = Peer::start_with(dir.path(), &[(UNIDENTIFIED, "1")]);
    assert_eq!(other.ask("lock"), "ok");
    app.crash().await;
    assert_eq!(other.ask("waited-for"), "ok");
    assert_eq!(other.ask("held v2"), "ok");
    until(|| app.starts() == ["v1", "v2"]).await;
    let theirs = app.entry();
    assert_eq!(theirs.as_ref().unwrap().pid, 0);
    assert_eq!(other.ask("unlock"), "ok");
    time_for_a_restart().await;
    let (restarts, starts, entry) = (app.count("restarted"), app.starts(), app.entry());
    if restarts > 0 {
        app.change(&app.lock().await, "stop").await.unwrap();
    }
    assert_eq!(other.ask("user stop 1"), "ok");
    assert_eq!((restarts, starts), (0, vec!["v1".into(), "v2".into()]));
    assert!(entry == theirs, "the newer entry was written over");
}

/// Deploys `v1` and ends the runtime of its supervisor, so nobody waits for the child any
/// more. One thread runs everything in turns: without a pause after the deploy, the
/// supervisor has not run once.
fn deploy_and_lose_the_supervisor(app: &App, it_ran: bool) -> i32 {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        app.change(&app.lock().await, "v1").await.unwrap();
        if it_ran {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    drop(runtime);
    let pid = app.entry().unwrap().pid;
    assert!(is_alive(pid));
    pid
}

fn has_ended(pid: i32) -> bool {
    matches!(probe_pid(pid), LiveProcessProbe::NotFound)
}

/// A start looks at the child itself. It neither trusts the old number nor starts a second one.
#[test]
fn a_start_does_not_trust_the_number_of_a_child_without_a_supervisor() {
    for it_ran in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let given_away = Arc::new(AtomicBool::new(false));
        let other_has_it = Arc::clone(&given_away);
        let app = App::with(dir.path(), |native| {
            native.set_stat_fn(move |pid| match other_has_it.load(Ordering::SeqCst) {
                true => Stats {
                    alive: true,
                    ..Stats::default()
                },
                false => os_stats(pid),
            });
        });
        let pid = deploy_and_lose_the_supervisor(&app, it_ran);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            until(|| app.starts() == ["v1"]).await;
            app.change(&app.lock().await, "start").await.unwrap();
            time_for_a_restart().await;
            assert_eq!(app.starts(), ["v1"], "started beside the running child");

            fs::write(app.folder().join("crash"), "").unwrap();
            until(|| has_ended(pid)).await;
            given_away.store(true, Ordering::SeqCst);
            app.change(&app.lock().await, "start").await.unwrap();
            let started = tokio::time::timeout(LONG / 3, async {
                until(|| app.starts() == ["v1", "v1"]).await;
            });
            assert!(started.await.is_ok(), "supervisor ran: {it_ran}: no start");
            given_away.store(false, Ordering::SeqCst);
            app.change(&app.lock().await, "stop").await.unwrap();
        });
    }
}

#[test]
fn a_change_does_not_wait_for_a_supervisor_that_never_ran() {
    for change in ["stop", "restart", "v2", "remove"] {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(dir.path());
        let pid = deploy_and_lose_the_supervisor(&app, false);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            until(|| app.starts() == ["v1"]).await;
            let held = app.lock().await;
            let done = tokio::time::timeout(LONG, app.change(&held, change)).await;
            if done.is_err() {
                cashpilot_desktop_native::native::os_signal(pid as u32, true).unwrap();
            }
            done.unwrap_or_else(|_| panic!("{change} still waits"))
                .unwrap();
            assert!(has_ended(pid), "{change}");
            assert!(!app.folder().join("overlap").exists());
            if change == "restart" || change == "v2" {
                app.change(&held, "stop").await.unwrap();
            }
        });
    }
}

/// An app whose signals for its own children do nothing, as for a child that hangs in the
/// kernel. Answers the last child it identified too.
fn with_children_that_hang(dir: &Path) -> (App, Arc<Mutex<i32>>) {
    let child = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&child);
    let app = App::with(dir, |native| {
        native.list_wait = Duration::from_millis(300);
        native.set_signal_fn(|_, _| Ok(()));
        native.set_identity_fn(move |pid| {
            *seen.lock().unwrap() = pid;
            cashpilot_desktop_native::native::os_identity(pid)
        });
    });
    (app, child)
}

/// No entry names the child, so the app itself has to know it: no second one starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_child_that_is_not_recorded_and_does_not_end_is_not_forgotten() {
    for given_up in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (app, child) = with_children_that_hang(dir.path());
        let list = lock_list(dir.path());
        let held = app.lock().await;
        // Counted from the child on: a busy disk can hold up the deploy before it.
        let limit = async {
            until(|| *child.lock().unwrap() != 0).await;
            tokio::time::sleep(Duration::from_millis(if given_up { 100 } else { 15_000 })).await;
        };
        let first = tokio::select! {
            done = app.change(&held, "v1") => Some(done),
            () = limit => None,
        };
        let pid = *child.lock().unwrap();
        let kill = || cashpilot_desktop_native::native::os_signal(pid as u32, true).unwrap();
        if first.is_none() != given_up {
            kill();
            panic!("given up: {given_up}: it waited without a limit");
        }
        assert!(first.is_none_or(|done| done.is_err()));
        assert!(is_alive(pid) && app.entry().is_none());
        drop(list);

        // The entry of an earlier deploy, so that a start has something to start.
        update_entry(&held, |entry| {
            *entry = Some(NativeRegistryEntry {
                slug: "demo".into(),
                bin_path: app.folder().join("earner").display().to_string(),
                sha256: hex::encode(Sha256::digest(earner("v1"))),
                desired: "stopped".into(),
                ..Default::default()
            })
        })
        .unwrap();
        let second = app.change(&held, "start").await;
        let starts = app.starts();
        kill();
        assert_not_confirmed(second);
        assert_eq!(starts, ["v1"], "started beside the first one");
        until(|| has_ended(pid)).await;
        app.change(&held, "start").await.unwrap();
        until(|| app.starts() == ["v1", "v1"]).await;
        let pid = app.entry().unwrap().pid;
        let stop = app.change(&held, "stop");
        let end = async { cashpilot_desktop_native::native::os_signal(pid as u32, true).unwrap() };
        tokio::join!(stop, end).0.unwrap();
    }
}

/// The same for a restart after a crash. A second manager on the folder gets the service only
/// once that child has ended, and this app says meanwhile why it does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_that_is_not_recorded_keeps_the_service_until_it_has_ended() {
    let dir = tempfile::tempdir().unwrap();
    let (app, child) = with_children_that_hang(dir.path());
    let second = App::new(dir.path());
    app.deploy_first().await;
    let first = app.entry().unwrap().pid;
    let list = lock_list(dir.path());
    app.crash().await;
    until(|| app.starts() == ["v1", "v1"]).await;
    until(|| *child.lock().unwrap() != first).await;
    let pid = *child.lock().unwrap();
    let stop = async {
        let held = second.lock().await;
        let alive = is_alive(pid);
        (alive, second.change(&held, "stop").await)
    };
    let refused = async {
        let refused = app.native.lock_for_change("demo", "Demo", 5).await;
        let refused = refused.map(drop);
        drop(list);
        cashpilot_desktop_native::native::os_signal(pid as u32, true).unwrap();
        refused
    };
    let ((alive, stopped), refused) = tokio::join!(stop, refused);
    assert!(!alive, "the second manager got the service too early");
    assert_not_confirmed(refused);
    stopped.unwrap();
    assert!(!is_alive(pid) && !is_alive(app.entry().unwrap().pid));
}

/// A start in this process fails or is given up, and its child does not end. The other Desktop
/// process starts the same service only after that end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_process_starts_nothing_beside_a_child_that_is_not_recorded() {
    for given_up in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut other = Peer::start(dir.path());
        assert_eq!(other.ask("user v1 1"), "ok");
        assert_eq!(other.ask("user stop 1"), "ok");
        let (app, child) = with_children_that_hang(dir.path());
        let before = app.starts().len();
        let list = lock_list(dir.path());
        let held = app.lock().await;
        other.send("user start 1");
        until(|| held.someone_waits()).await;
        let known = until(|| given_up && *child.lock().unwrap() != 0);
        let first = tokio::select! {
            done = app.change(&held, "start") => Some(done),
            () = known => None,
        };
        let pid = *child.lock().unwrap();
        until(|| app.starts().len() > before).await;
        drop(list);
        drop(held);
        // The other process tries much more often than this one gives up.
        let refused = app.native.lock_for_change("demo", "Demo", 5).await;
        let refused = refused.map(drop);
        // If this one gets the service, so does the other one.
        let beside = refused.is_ok().then(|| other.answer());
        let (starts, alive) = (app.starts().len(), is_alive(pid));
        cashpilot_desktop_native::native::os_signal(pid as u32, true).unwrap();
        assert_eq!(beside, None, "the other process started beside the child");
        assert_eq!(other.answer(), "ok");
        let ended = !is_alive(pid);
        let next = app.entry().unwrap().pid;
        let runs = is_alive(next);
        assert_eq!(other.ask("user stop 1"), "ok");
        assert_eq!(first.is_none(), given_up);
        assert!(first.is_none_or(|done| done.is_err()));
        assert!(alive, "the child was meant to hang");
        assert_eq!(starts, before + 1, "started beside the first one");
        assert_not_confirmed(refused);
        assert!(ended && runs && next != pid);
    }
}

/// Two such entries can differ only in `started_at`, which has whole seconds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_later_start_has_the_time_of_an_unidentified_one() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::with(dir.path(), unidentified);
    for change in ["v1", "restart", "crash", "crash"] {
        if change == "crash" {
            let before = app.starts().len();
            app.crash().await;
            until(|| app.starts().len() > before).await;
        } else {
            app.change(&app.lock().await, change).await.unwrap();
        }
        // The supervisor has the lock until its restart is done.
        let _held = app.lock().await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let now = cashpilot_desktop_native::native::rfc3339_utc(now.as_secs() as i64);
        let same = app.entry().unwrap().started_at == now;
        assert!(!same, "{change}: the next start can look the same");
    }
    app.change(&app.lock().await, "stop").await.unwrap();
}

/// A start that nobody waits for any more has ended its child before the lock is let go, so
/// a removal does not delete the files under it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_is_given_up_has_ended_its_child_before_the_next_change() {
    let dir = tempfile::tempdir().unwrap();
    let started = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&started);
    let app = App::with(dir.path(), |native| {
        native.set_identity_fn(move |pid| {
            *seen.lock().unwrap() = pid;
            cashpilot_desktop_native::native::os_identity(pid)
        });
    });
    app.deploy_first().await;
    app.change(&app.lock().await, "stop").await.unwrap();
    for round in 0..5 {
        *started.lock().unwrap() = 0;
        let list = lock_list(dir.path());
        let held = app.lock().await;
        let started_at = Instant::now();
        let start = app.native.start(&held, "demo");
        let given_up = tokio::time::timeout(Duration::from_millis(200), start).await;
        let took = started_at.elapsed();
        let pid = *started.lock().unwrap();
        let alive = is_alive(pid);
        assert!(given_up.is_err() && pid > 0);
        assert!(!alive, "round {round}: the child still ends after {took:?}");
        drop(list);
    }
    app.change(&app.lock().await, "remove").await.unwrap();
    assert!(!app.folder().exists());
}

/// The process ends on the first signal, and its number goes to another program.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_number_that_was_given_away_gets_no_second_signal() {
    let dir = tempfile::tempdir().unwrap();
    let given_away = Arc::new(AtomicBool::new(false));
    let signals = Arc::new(Mutex::new(Vec::new()));
    let (now, sent) = (Arc::clone(&given_away), Arc::clone(&signals));
    let app = installed(dir.path(), |native| {
        native.set_probe_fn(move |pid| match pid {
            4242 => ProcessProbe::Alive(ProcessIdentity {
                exe_path: "/bin/theirs".into(),
                create_time_ms: if now.load(Ordering::SeqCst) { 999 } else { 111 },
            }),
            pid => probe_pid(pid).into(),
        });
        native.set_verified_signal_fn(move |pid, exe, created, kill| {
            sent.lock()
                .unwrap()
                .push((pid, exe.to_owned(), created, kill));
            given_away.store(true, Ordering::SeqCst);
            Ok(())
        });
    })
    .await;
    update_entry(&*app.lock().await, |entry| {
        let entry = entry.as_mut().unwrap();
        entry.pid = 4242;
        entry.exe_path = "/bin/theirs".into();
        entry.create_time = 111;
        entry.desired = "running".into();
    })
    .unwrap();
    app.change(&app.lock().await, "stop").await.unwrap();
    let signals = signals.lock().unwrap();
    assert_eq!(*signals, [(4242, "/bin/theirs".to_owned(), 111, false)]);
}

/// The time a service gets to end is its own, also when another window started it. And a
/// process that has ended counts as ended, even while its parent has not looked at it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_of_another_window_gets_the_time_of_its_service() {
    let dir = tempfile::tempdir().unwrap();
    let app = installed(dir.path(), |_| {}).await;
    for (script, timeout, least) in [("trap '' TERM", 2, 2), (":", 60, 0)] {
        let mut theirs = Named::start(&app, script, true).await;
        let held = app.lock().await;
        let started = Instant::now();
        app.native.stop(&held, "demo", timeout).await.unwrap();
        let took = started.elapsed();
        assert!(!theirs.runs(), "{script}: it lives on");
        assert!(took >= Duration::from_secs(least), "{script}: {took:?}");
        assert!(took < Duration::from_secs(12), "{script}: {took:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_that_cannot_be_confirmed_is_not_called_a_stop() {
    let dir = tempfile::tempdir().unwrap();
    // How many looks at a process fail from now on.
    let failing = Arc::new(Mutex::new(0_u32));
    let left = Arc::clone(&failing);
    let app = installed(dir.path(), |native| {
        native.set_probe_fn(move |pid| {
            let mut left = left.lock().unwrap();
            if *left == 0 {
                return probe_pid(pid).into();
            }
            *left -= 1;
            ProcessProbe::Unreadable {
                create_time_ms: None,
                reason: "no answer".into(),
            }
        });
    })
    .await;
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("user start 1"), "ok");
    let before = app.entry();
    let theirs = before.as_ref().unwrap().pid;
    *failing.lock().unwrap() = u32::MAX;
    for change in ["v2", "remove", "start", "restart"] {
        assert_not_confirmed(app.change(&app.lock().await, change).await);
        assert!(app.entry() == before, "{change} changed the list");
        assert!(app.folder().join("earner").exists());
    }
    assert_not_confirmed(app.change(&app.lock().await, "stop").await);
    assert!(is_alive(theirs));
    assert_eq!(app.native.list().unwrap()[0].status, "running");
    let entry = app.entry().unwrap();
    assert_eq!((entry.desired.as_str(), entry.pid), ("stopped", theirs));

    // It can be identified again. A start keeps it, and says so in the list.
    *failing.lock().unwrap() = 0;
    app.change(&app.lock().await, "start").await.unwrap();
    assert!(app.entry() == before);
    assert!(!app.folder().join("overlap").exists());

    // A look that fails for a moment does not matter.
    *failing.lock().unwrap() = 3;
    app.change(&app.lock().await, "stop").await.unwrap();
    until(|| !is_alive(theirs)).await;
    assert_eq!(app.entry().unwrap().pid, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removal_keeps_the_files_until_the_process_has_ended() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("native/demo/earner");
    let kept = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&kept);
    let app = installed(dir.path(), |native| {
        // The process takes a moment to end.
        native.set_verified_signal_fn(move |pid, exe, created, kill| {
            let (exe, program, seen) = (exe.to_owned(), program.clone(), Arc::clone(&seen));
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(700));
                seen.store(program.exists(), Ordering::SeqCst);
                signal_verified_pid(pid, &exe, created, kill)
            });
            Ok(())
        });
    })
    .await;
    let mut theirs = Named::start(&app, ":", true).await;
    app.change(&app.lock().await, "remove").await.unwrap();
    assert!(!theirs.runs(), "removed while it ran");
    assert!(kept.load(Ordering::SeqCst), "the files went first");
    assert!(!app.folder().exists());
    assert!(app.entry().is_none());
}

/// Start `change` here while the other process makes `theirs`, and wait for it.
async fn change_after(app: &App, other: &mut Peer, theirs: &str, change: &str) {
    assert_eq!(other.ask("lock"), "ok");
    let ours = async { app.change(&app.lock().await, change).await };
    let first = async {
        assert_eq!(other.ask("waited-for"), "ok");
        assert_eq!(other.ask(&format!("held {theirs}")), "ok");
        // Its program must run, or it could not leave a trace.
        until(|| app.runs()).await;
        assert_eq!(other.ask("unlock"), "ok");
    };
    let (done, ()) = tokio::join!(ours, first);
    done.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_finds_what_was_started_while_it_waited() {
    let dir = tempfile::tempdir().unwrap();
    let app = installed(dir.path(), |_| {}).await;
    let mut other = Peer::start(dir.path());
    change_after(&app, &mut other, "v2", "start").await;
    time_for_a_restart().await;
    assert_eq!(app.starts(), ["v1", "v2"], "it was started twice");
    app.change(&app.lock().await, "stop").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deploy_finds_what_was_deployed_while_it_waited() {
    let dir = tempfile::tempdir().unwrap();
    let app = installed(dir.path(), |_| {}).await;
    let mut other = Peer::start(dir.path());
    change_after(&app, &mut other, "v2", "v3").await;
    until(|| app.starts() == ["v1", "v2", "v3"]).await;
    assert!(
        !app.folder().join("overlap").exists(),
        "v2 was left running"
    );
    assert!(app.entry().unwrap().url.ends_with("v3"));
    app.change(&app.lock().await, "stop").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_cannot_be_recorded_leaves_no_process() {
    let dir = tempfile::tempdir().unwrap();
    let started = Arc::new(Mutex::new(0));
    let seen = Arc::clone(&started);
    let first_kill = Mutex::new(None);
    let app = App::with(dir.path(), |native| {
        native.list_wait = Duration::from_millis(700);
        native.set_identity_fn(move |pid| {
            *seen.lock().unwrap() = pid;
            cashpilot_desktop_native::native::os_identity(pid)
        });
        // The first kill takes a while, so a start that does not wait for it is seen.
        native.set_signal_fn(move |pid, kill| {
            if kill {
                let mut first = first_kill.lock().unwrap();
                if first.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(200) {
                    return Ok(());
                }
            }
            cashpilot_desktop_native::native::os_signal(pid, kill)
        });
    });
    app.deploy_first().await;
    app.change(&app.lock().await, "stop").await.unwrap();
    let before = app.entry();
    // A shell that is killed can leave a copy of itself for a moment. One that lives on is
    // there for a minute.
    let limit = Duration::from_secs(15);
    let gone = || {
        let running = Command::new("pgrep").arg("-f").arg(app.folder()).output();
        running.unwrap().stdout.is_empty()
    };
    let list = lock_list(dir.path());
    let held = app.lock().await;
    *started.lock().unwrap() = 0;
    let refused = tokio::time::timeout(limit, app.change(&held, "start")).await;
    let refused = refused.expect("the process lives on").unwrap_err();
    // The service itself has ended before anybody else can change it.
    let pid = *started.lock().unwrap();
    assert!(pid > 0 && pid != std::process::id() as i32);
    assert!(has_ended(pid), "the service still ends");
    drop(held);
    assert!(
        refused.to_string().contains("native/state.json"),
        "{refused}"
    );
    let ended = tokio::time::timeout(limit, until(gone)).await;
    assert!(ended.is_ok(), "the process lives on");
    drop(list);
    assert!(app.entry() == before);

    // The same for a start that nobody waits for any more.
    let list = lock_list(dir.path());
    let held = app.lock().await;
    let given_up =
        tokio::time::timeout(Duration::from_millis(300), app.native.start(&held, "demo"));
    assert!(given_up.await.is_err());
    let ended = tokio::time::timeout(limit, until(gone)).await;
    assert!(ended.is_ok(), "the process lives on");
    drop(list);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_writes_its_entry_again_until_it_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let pid = app.entry().unwrap().pid;
    let mut other = Peer::start(dir.path());
    assert_eq!(other.ask("list-lock"), "ok");
    let held = app.lock().await;
    let stop = app.change(&held, "stop");
    let release = async {
        until(|| !is_alive(pid)).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(app.entry().unwrap().desired, "running");
        assert_eq!(other.ask("list-unlock"), "ok");
    };
    let (stopped, ()) = tokio::join!(stop, release);
    stopped.unwrap();
    assert_eq!(app.entry().unwrap().desired, "stopped");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_that_cannot_be_saved_says_what_may_follow() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::with(dir.path(), |native| {
        native.list_wait = Duration::from_millis(300);
    });
    app.deploy_first().await;
    let pid = app.entry().unwrap().pid;
    let list = lock_list(dir.path());
    let text = app.change(&app.lock().await, "stop").await.unwrap_err();
    assert!(!is_alive(pid));
    assert!(
        text.to_string().starts_with(
            "demo is stopped now, but CashPilotClub could not save that. It may start again by itself or with the app."
        ),
        "{text}"
    );
    drop(list);
    // As the text says, another stop saves it.
    app.change(&app.lock().await, "stop").await.unwrap();
    assert_eq!(app.entry().unwrap().desired, "stopped");

    let list = lock_list(dir.path());
    let text = app.change(&app.lock().await, "remove").await.unwrap_err();
    assert!(text.to_string().contains("still in the list"), "{text}");
    drop(list);
    app.change(&app.lock().await, "remove").await.unwrap();
    assert!(app.entry().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_person_waits_for_a_limited_time_and_reads_why() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    let _held = ServiceLocks::new(dir.path()).try_lock("demo").unwrap();
    for (stop_timeout, limit) in [(5, 240), (60, 240), (600, 780)] {
        let started = tokio::time::Instant::now();
        let refused = app.native.lock_for_change("demo", "Demo", stop_timeout);
        assert_eq!(
            refused.await.unwrap_err().to_string(),
            "Another change of Demo is still running. Nothing was changed, and Demo may start when it finishes. Try again then."
        );
        assert_eq!(started.elapsed().as_secs(), limit);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lock_of_another_service_or_folder_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    let before = app.entry();
    for wrong in [
        app.native.locks().try_lock("other").unwrap(),
        ServiceLocks::new(elsewhere.path())
            .try_lock("demo")
            .unwrap(),
    ]
    .map(Arc::new)
    {
        for change in ["start", "stop", "restart", "remove", "v2"] {
            assert!(app.change(&wrong, change).await.is_err(), "{change}");
        }
    }
    assert!(app.entry() == before);
    assert_eq!(app.starts(), ["v1"]);
    app.change(&app.lock().await, "stop").await.unwrap();
}

/// The uninstaller comes in the middle of an update. It waits, and then ends the process
/// the update has started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_uninstaller_waits_for_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    app.deploy_first().await;
    fs::write(dir.path().join("hold-v2"), "").unwrap();
    let mut other = Peer::start(dir.path());
    other.send("user v2 1");
    until(|| fs::read(dir.path().join("downloading")).unwrap() == b"v2").await;
    let app_dir = dir.path().to_owned();
    let removal = tokio::task::spawn_blocking(move || {
        remove_native_earners_with_hooks(&app_dir, &LiveUninstallHooks)
    });
    time_for_a_restart().await;
    assert!(!removal.is_finished(), "cleanup did not wait");
    assert_eq!(app.starts(), ["v1"]);
    fs::remove_file(dir.path().join("hold-v2")).unwrap();
    assert_eq!(other.answer(), "ok");
    let summary = removal.await.unwrap().unwrap();
    assert_eq!(summary.removed, ["demo"]);
    let gone = || {
        let running = Command::new("pgrep").arg("-f").arg(app.folder()).output();
        running.unwrap().stdout.is_empty()
    };
    until(gone).await;
    assert!(!app.folder().exists());
    assert!(!app.native.state_path().exists());
}

/// The supervisor compares the entry in the file with the one it wrote. A field that comes
/// back changed, or that somebody else writes, would end the restarts without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_crash_is_followed_by_a_restart_with_all_fields_set() {
    let dir = tempfile::tempdir().unwrap();
    let app = App::new(dir.path());
    let mut spec = spec("v1");
    let nasty = "a \"q\" \\ é 日本 \u{1F600} \u{2028} \u{7f} \t=x";
    spec.service.command = "--one two --flag=é".into();
    spec.service.env = vec![
        ("KEY".into(), nasty.into()),
        ("EMPTY".into(), String::new()),
    ];
    spec.service.resources = cashpilot_desktop_native::native::ResourceLimits {
        mem_limit: "512m".into(),
        oom_score_adj: Some(-500),
    };
    spec.env.insert("MORE".into(), nasty.into());
    let held = app.lock().await;
    app.native.deploy(&held, &spec, None).await.unwrap();
    // A stop another window could not confirm, taken back by a start.
    update_entry(&held, |e| e.as_mut().unwrap().desired = "stopped".into()).unwrap();
    app.native.start(&held, "demo").await.unwrap();
    drop(held);
    for n in 1..=3 {
        until(|| app.starts().len() == n).await;
        fs::write(app.folder().join("crash"), "").unwrap();
        until(|| app.count("restarted") == n).await;
    }
    until(|| app.starts().len() == 4).await;
    let e = app.entry().unwrap();
    assert!(
        !e.args.is_empty()
            && e.env.len() >= 2
            && !e.extra.is_empty()
            && !e.exe_path.is_empty()
            && e.create_time != 0
    );
    app.change(&app.lock().await, "stop").await.unwrap();
}
