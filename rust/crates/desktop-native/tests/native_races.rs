//! What ends or changes a start of a program in the middle: a stop, a removal, a second app, and
//! the end of the app itself. These run on every system, Windows too. The program of the service
//! is this file under another name, and never a real node. There is no harness of the tests,
//! because `main` handles the flag that starts a program first, as the one of the app does.

use cashpilot_desktop_app::{BoxFuture, FakeDirectStart};
use cashpilot_desktop_native::firewall::{HostFirewall, NoWindowsFirewall};
use cashpilot_desktop_native::native::{
    Downloader, Gate, NATIVE_GATE_FLAG, NativeBinary, NativeDeploySpec, NativeError,
    NativeProvider, NativeService, go_os_arch, run_native_gate,
};
use cashpilot_desktop_runtime::fault::set_hook;
use cashpilot_desktop_runtime::process_probe::{
    LiveProcessProbe, is_pid_alive, list_candidate_pids, look_at_pid, signal_pid,
};
use cashpilot_desktop_runtime::service_lock::ServiceLock;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SLUG: &str = "demo";
const NODE: &str = "--test-node";
const PROGRAM: &str = "earner.exe";
const URL: &str = "https://example.invalid/earner";
/// What a second app does, in which folder, and where it is killed.
const ROLE: &str = "CASHPILOT_TEST_ROLE";
const FOLDER: &str = "CASHPILOT_TEST_FOLDER";
const ENDS_AT: &str = "CASHPILOT_TEST_ENDS_AT";
/// Each test is a process of its own, and this names it.
const TEST: &str = "CASHPILOT_TEST_NAME";
/// A folder that the test, its apps and their gates know. While `hold` is in it, no gate goes on,
/// and one that waits says so.
const SIGNS: &str = "CASHPILOT_TEST_SIGNS";
const HOLD: &str = "hold";
const WAITS: &str = "waits";
/// The program notes each of its processes here, so a process that never ran is not in it.
const RAN: &str = "ran";
/// The folder of the app is in a user folder like this one: with an accent, with a letter that no
/// code page of Western Europe has, and with a space.
const USER: &str = "Bego\u{f1}a \u{141}ukasz ";
const LONG: Duration = Duration::from_secs(20);
/// No test hangs: it ends itself after this.
const MOST: Duration = Duration::from_secs(4 * 60);

struct ItselfAsProgram;

impl Downloader for ItselfAsProgram {
    fn get<'a>(&'a self, _: &'a str, _: u64) -> BoxFuture<'a, Result<(u16, Vec<u8>), String>> {
        Box::pin(async { Ok((200, itself())) })
    }
}

fn itself() -> Vec<u8> {
    fs::read(std::env::current_exe().unwrap()).unwrap()
}

/// The program of the service: it stays, but never longer than two minutes.
fn the_program() {
    let own = std::env::current_exe().unwrap();
    let folder = own.ancestors().nth(3).unwrap();
    let mut ran = fs::OpenOptions::new();
    let mut ran = ran.create(true).append(true).open(folder.join(RAN));
    let version = std::env::args().nth(2).unwrap_or_default();
    let own = std::process::id() as i32;
    let line = format!("{own} {version} {}\n", start_time(own).unwrap_or_default());
    ran.as_mut().unwrap().write_all(line.as_bytes()).unwrap();
    std::thread::sleep(Duration::from_secs(120));
}

/// When the system started this process, or `None` when it does not say.
fn start_time(pid: i32) -> Option<i64> {
    match look_at_pid(pid) {
        LiveProcessProbe::Alive(id) => Some(id.create_time_ms),
        LiveProcessProbe::Unreadable { create_time_ms, .. } => create_time_ms,
        LiveProcessProbe::NotFound => None,
    }
}

/// Whether the process that began at `start` is still there. Windows soon gives the number of an
/// ended process to another one, and only the time of its start tells the two apart. A `start` of
/// 0 is one that the system did not say.
fn still_there(pid: i32, start: i64) -> bool {
    let is_another = || start != 0 && start_time(pid).is_some_and(|now| now != start);
    is_pid_alive(pid) && !(cfg!(windows) && is_another())
}

/// The app starts itself as the gate, so a test can hold each start there.
fn the_gate() -> i32 {
    let hold = sign(HOLD);
    if hold.exists() {
        fs::write(sign(WAITS), "").unwrap();
        let start = Instant::now();
        while hold.exists() && start.elapsed() < LONG {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    run_native_gate()
}

fn sign(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(SIGNS).unwrap()).join(name)
}

fn provider(app: &Path) -> Arc<NativeProvider> {
    let mut p = NativeProvider::new(
        app,
        Arc::new(FakeDirectStart::default()),
        Arc::new(HostFirewall(NoWindowsFirewall)),
        Arc::new(ItselfAsProgram),
    );
    let (os, arch) = go_os_arch();
    p.set_platform(os, arch);
    p.set_hostname("box");
    p.backoff_min = Duration::from_millis(20);
    p.backoff_max = Duration::from_millis(40);
    p.stop_timeout = Duration::from_secs(2);
    p.set_gate(Gate::of_this_app());
    Arc::new(p)
}

fn version(name: &str) -> NativeDeploySpec {
    let (os, arch) = go_os_arch();
    let binary = NativeBinary {
        os: os.into(),
        arch: arch.into(),
        url: URL.into(),
        sha256: hex::encode(Sha256::digest(itself())),
        archive: "none".into(),
        bin: PROGRAM.into(),
        args: format!("{NODE} {name}"),
        firewall_block: vec![],
    };
    NativeDeploySpec {
        slug: SLUG.into(),
        service: NativeService {
            name: "Demo".into(),
            binaries: vec![binary],
            ..Default::default()
        },
        ..Default::default()
    }
}

/// What the user can do with the service, in this app or in a second one.
async fn act(p: &Arc<NativeProvider>, what: &str) -> Result<(), String> {
    let held = lock(p).await?;
    let done = match what {
        "start" => p.start(&held, SLUG).await,
        "stop" => p.stop(&held, SLUG, 0).await,
        "remove" => p.remove(&held, SLUG, 0).await,
        update => p.deploy(&held, &version(update), None).await.map(drop),
    };
    done.map_err(|e| e.to_string())
}

async fn lock(p: &Arc<NativeProvider>) -> Result<Arc<ServiceLock>, String> {
    let held = p.lock_for_change(SLUG, "Demo", 0).await;
    held.map_err(|e| e.to_string())
}

/// A second app: another process with its own provider on the same folder. The hook of the points
/// is one of a thread, so this process has a single one.
fn second_app(role: &str) {
    let app = PathBuf::from(std::env::var_os(FOLDER).unwrap());
    if let Ok(end) = std::env::var(ENDS_AT) {
        set_hook(Some(Box::new(move |point| {
            if point == end {
                std::process::abort();
            }
            Ok(())
        })));
    }
    let on = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    on.block_on(async {
        let p = provider(&app);
        println!("begins");
        let done = act(&p, role).await;
        println!("{done:?}");
        p.detach_all().await;
    });
}

struct SecondApp {
    process: Child,
    says: BufReader<ChildStdout>,
}

impl SecondApp {
    /// It has begun, and soon it waits for the lock of the service when somebody has it.
    fn does(home: &Home, role: &str, ends_at: Option<&str>) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.env(ROLE, role).env(FOLDER, home.path());
        if let Some(point) = ends_at {
            command.env(ENDS_AT, point);
        }
        let mut process = command.stdout(Stdio::piped()).spawn().unwrap();
        let says = BufReader::new(process.stdout.take().unwrap());
        let mut app = Self { process, says };
        assert_eq!(app.line(), "begins");
        app
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        self.says.read_line(&mut line).unwrap();
        line.trim().to_owned()
    }

    fn still_waits(&mut self) -> bool {
        std::thread::sleep(Duration::from_millis(300));
        self.process.try_wait().unwrap().is_none()
    }

    /// What it answers, and it has ended. A program that wrongly stays behind it can hold its
    /// output open, so nobody waits for the end of that: what an ended app said is there already.
    async fn done(mut self) -> String {
        let mut ended = || self.process.try_wait().unwrap().is_some();
        assert!(
            within(3 * LONG, &mut ended).await,
            "the second app does not end"
        );
        let (say, said) = std::sync::mpsc::channel();
        std::thread::spawn(move || say.send(self.line()));
        said.recv_timeout(Duration::from_secs(5))
            .unwrap_or_default()
    }
}

/// A data folder with the service in it. Every process of its program ends with the test.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn empty() -> Self {
        let dir = tempfile::Builder::new().prefix(USER).tempdir();
        Self { dir: dir.unwrap() }
    }

    /// The first version was started, and with `stopped` it was stopped again.
    async fn with_service(stopped: bool) -> (Self, Arc<NativeProvider>) {
        let home = Self::empty();
        let p = provider(home.path());
        act(&p, "v1").await.unwrap();
        home.one_runs(&p, "v1").await;
        if stopped {
            act(&p, "stop").await.unwrap();
            home.none_runs().await;
        }
        (home, p)
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn program(&self) -> PathBuf {
        self.path().join("native").join(SLUG).join(PROGRAM)
    }

    /// From now on a start stops in the gate, before there is a process of the program.
    fn hold(&self) {
        let _ = fs::remove_file(sign(WAITS));
        fs::write(sign(HOLD), "").unwrap();
    }

    async fn a_start_waits(&self) {
        let waits = || sign(WAITS).exists();
        assert!(within(LONG, waits).await, "no start came to the gate");
    }

    fn go_on(&self) {
        fs::remove_file(sign(HOLD)).unwrap();
    }

    /// The processes that ran, with their version.
    fn ran(&self) -> Vec<(i32, String)> {
        let ran = self.ran_since().into_iter();
        ran.map(|(pid, version, _)| (pid, version)).collect()
    }

    /// The same, each with the time of its start, or 0 when the system did not say it.
    fn ran_since(&self) -> Vec<(i32, String, i64)> {
        let text = fs::read_to_string(self.path().join(RAN)).unwrap_or_default();
        text.lines()
            .filter_map(|line| {
                let (pid, rest) = line.split_once(' ')?;
                let (version, start) = rest.split_once(' ')?;
                let (pid, start) = (pid.parse().unwrap(), start.parse().ok()?);
                Some((pid, version.to_owned(), start))
            })
            .collect()
    }

    /// The processes of the program that are there. One that does not run yet counts too, so the
    /// system is asked by the place of the program.
    fn there(&self) -> Vec<i32> {
        let plain = |path: &Path| {
            let text = path.display().to_string();
            let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
            match cfg!(windows) {
                true => text.to_ascii_lowercase(),
                false => text.to_owned(),
            }
        };
        let program = self.program();
        let mut names = vec![plain(&program)];
        names.extend(fs::canonicalize(&program).map(|real| plain(&real)));
        let is_it = |pid: &i32| match look_at_pid(*pid) {
            LiveProcessProbe::Alive(id) => names.contains(&plain(Path::new(&id.exe_path))),
            LiveProcessProbe::Unreadable {
                exe_hint: Some(exe),
                ..
            } => names.contains(&plain(Path::new(&exe))),
            _ => false,
        };
        let mut found: Vec<i32> = list_candidate_pids()
            .unwrap()
            .into_iter()
            .map(|(pid, _)| pid as i32)
            .filter(is_it)
            .collect();
        let ran = self.ran_since().into_iter();
        let ran = ran.filter(|(pid, _, start)| still_there(*pid, *start));
        found.extend(ran.map(|(pid, ..)| pid));
        found.sort_unstable();
        found.dedup();
        found
    }

    /// None is there, and none comes back: whoever looks after a service starts it again within
    /// 40 ms here.
    async fn none_runs(&self) {
        let ended = within(LONG, || self.there().is_empty()).await;
        assert!(ended, "still there: {:?}", self.there());
        let since = self.ran().len();
        tokio::time::sleep(Duration::from_millis(700)).await;
        let (there, ran) = (self.there(), self.ran_since());
        let who: Vec<_> = there.iter().map(|pid| look_at_pid(*pid)).collect();
        assert_eq!(there, [0; 0], "it came back: {who:?} of {ran:?}");
        assert_eq!(ran.len(), since, "it came back: {ran:?}");
    }

    /// Exactly one runs, of this version, and the list has this one.
    async fn one_runs(&self, p: &NativeProvider, version: &str) {
        let runs = || {
            let last = self.ran().pop();
            last.is_some_and(|(pid, v)| v == version && self.there() == [pid])
        };
        let runs_alone = within(LONG, runs).await;
        let (there, ran) = (self.there(), self.ran());
        assert!(runs_alone, "wanted one {version}: {there:?} of {ran:?}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (now, ran) = (self.there(), self.ran_since());
        assert_eq!(now, there, "it did not stay the only one of {ran:?}");
        let entry = p.read_registry().unwrap().entries.remove(SLUG).unwrap();
        assert_eq!(
            ([entry.pid].as_slice(), &*entry.desired),
            (&*there, "running")
        );
        assert!(!entry.extra.contains_key("starting"));
    }

    /// After the kill at `moment`: the list has the process from `noted` on, that process is gone,
    /// and the wish is the one of before. Only Windows notes nothing at the gate: elsewhere the
    /// gate becomes the program, so its number can be in the list already.
    fn the_list_after(&self, p: &NativeProvider, moment: &str, wish: &str) {
        let entry = p.read_registry().unwrap().entries.remove(SLUG).unwrap();
        if cfg!(windows) || moment != "gate" {
            assert_eq!(entry.pid > 0, moment == "noted demo", "{moment}: {entry:?}");
        }
        assert!(
            !still_there(entry.pid, entry.create_time),
            "{moment}: {entry:?}"
        );
        assert_eq!(entry.desired, wish, "{moment}: another wish");
    }

    fn wish(&self, p: &NativeProvider) -> Option<String> {
        let entry = p.read_registry().unwrap().entries.remove(SLUG);
        entry.map(|entry| entry.desired)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_file(sign(HOLD));
        for pid in self.there() {
            let _ = signal_pid(pid as u32, true);
        }
    }
}

async fn within(limit: Duration, mut is: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if is() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    is()
}

/// `first` in this app, and while it waits in the gate, `then` in this app or in a second one.
/// Both answer.
async fn during(
    home: &Home,
    p: &Arc<NativeProvider>,
    first: &'static str,
    then: &'static str,
    in_a_second_app: bool,
) -> (Result<(), String>, String) {
    home.hold();
    let app = Arc::clone(p);
    let first = tokio::spawn(async move { act(&app, first).await });
    home.a_start_waits().await;
    let then = if in_a_second_app {
        let mut second = SecondApp::does(home, then, None);
        assert!(second.still_waits(), "{then} did not wait for the start");
        home.go_on();
        second.done().await
    } else {
        let app = Arc::clone(p);
        let then = tokio::spawn(async move { act(&app, then).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!then.is_finished(), "it did not wait for the start");
        home.go_on();
        format!("{:?}", then.await.unwrap())
    };
    (first.await.unwrap(), then)
}

/// The stop is the last word: nothing runs, and nobody starts it again.
async fn a_stop_during_a_start_wins() {
    for in_a_second_app in [false, true] {
        let (home, p) = Home::with_service(true).await;
        let answers = during(&home, &p, "start", "stop", in_a_second_app).await;
        assert_eq!(answers, (Ok(()), "Ok(())".to_owned()), "{in_a_second_app}");
        home.none_runs().await;
        assert_eq!(home.wish(&p).as_deref(), Some("stopped"));
        assert!(home.program().exists());
        // It is stopped, and not broken.
        act(&p, "start").await.unwrap();
        home.one_runs(&p, "v1").await;
        act(&p, "stop").await.unwrap();
    }
}

/// Nothing runs, and neither the entry nor the program stays.
async fn a_removal_during_a_start_leaves_nothing() {
    for in_a_second_app in [false, true] {
        let (home, p) = Home::with_service(true).await;
        let answers = during(&home, &p, "start", "remove", in_a_second_app).await;
        assert_eq!(answers, (Ok(()), "Ok(())".to_owned()), "{in_a_second_app}");
        home.none_runs().await;
        assert_eq!(home.wish(&p), None);
        assert!(!home.program().parent().unwrap().exists());
    }
}

/// The new version is on its way when the second app stops the service. The stop came last. Then
/// both at the same time: whoever is last decides, and there are never two.
async fn an_update_against_a_stop_of_a_second_app_has_one_winner() {
    let (home, p) = Home::with_service(false).await;
    let answers = during(&home, &p, "v2", "stop", true).await;
    assert_eq!(answers, (Ok(()), "Ok(())".to_owned()));
    home.none_runs().await;
    assert_eq!(home.wish(&p).as_deref(), Some("stopped"));

    for round in ["v3", "v4", "v5"] {
        act(&p, "start").await.unwrap();
        let second = SecondApp::does(&home, "stop", None);
        act(&p, round).await.unwrap();
        assert_eq!(second.done().await, "Ok(())");
        match home.wish(&p).as_deref() {
            Some("running") => home.one_runs(&p, round).await,
            Some("stopped") => home.none_runs().await,
            wish => panic!("{round}: {wish:?}"),
        }
    }
    act(&p, "stop").await.unwrap();
}

/// Two apps start the same service. The second one finds it running.
async fn two_starts_make_one_program() {
    let (home, p) = Home::with_service(true).await;
    let answers = during(&home, &p, "start", "start", true).await;
    assert_eq!(answers, (Ok(()), "Ok(())".to_owned()));
    home.one_runs(&p, "v1").await;
    assert_eq!(
        home.ran().len(),
        2,
        "one of the setup and one of both starts"
    );
    act(&p, "stop").await.unwrap();
    home.none_runs().await;
}

/// The app is killed during the very first start. Nobody saw this service run, so the next app
/// leaves it alone until the user starts it.
async fn a_first_start_that_is_killed_is_not_made_up_for() {
    let moments: &[&str] = match cfg!(windows) {
        true => &["made demo", "noted demo"],
        false => &["noted demo"],
    };
    for moment in moments {
        let home = Home::empty();
        let app = SecondApp::does(&home, "v1", Some(moment));
        assert_eq!(app.done().await, "", "{moment}: it was not killed");
        home.none_runs().await;
        assert_eq!(home.ran(), [], "{moment}: it ran");

        let next = provider(home.path());
        let wish = home.wish(&next);
        assert_ne!(wish.as_deref(), Some("running"), "{moment}: it is wanted");
        assert!(next.take_over().await.unwrap().is_empty());
        home.none_runs().await;
        let entry = next.read_registry().unwrap().entries.remove(SLUG);
        let settled = entry.is_none_or(|entry| entry.pid == 0 && entry.desired == "stopped");
        assert!(settled, "{moment}: the start is still open");
        act(&next, "v1").await.unwrap();
        home.one_runs(&next, "v1").await;
        act(&next, "stop").await.unwrap();
        home.none_runs().await;
    }
}

/// The app is killed while it starts a service again whose program had crashed. The service was
/// wanted before, and it still is.
async fn a_service_that_was_wanted_stays_wanted_when_the_app_is_killed() {
    let moments: &[&str] = match cfg!(windows) {
        true => &["made demo", "noted demo"],
        false => &["noted demo"],
    };
    for moment in moments {
        let (home, first) = Home::with_service(false).await;
        first.detach_all().await;
        let pid = home.there()[0];
        signal_pid(pid as u32, true).unwrap();
        home.none_runs().await;
        let ran = home.ran();
        let app = SecondApp::does(&home, "start", Some(moment));
        assert_eq!(app.done().await, "", "{moment}: it was not killed");
        home.none_runs().await;
        assert_eq!(home.ran(), ran, "{moment}: it ran");
        if *moment == "noted demo" {
            home.the_list_after(&first, moment, "running");
        }
        assert_eq!(home.wish(&first).as_deref(), Some("running"), "{moment}");
        drop(first);

        let next = provider(home.path());
        act(&next, "start").await.unwrap();
        home.one_runs(&next, "v1").await;
        act(&next, "stop").await.unwrap();
        home.none_runs().await;
    }
}

/// The app is killed during a start. Its program ends without having run, and the next app starts
/// exactly one. At `made` its process is there and waits, which only Windows has, and at `noted`
/// the list has it.
async fn an_app_that_is_killed_during_a_start_leaves_nothing_behind() {
    let moments: &[&str] = match cfg!(windows) {
        true => &["gate", "made demo", "noted demo"],
        false => &["gate", "noted demo"],
    };
    for moment in moments {
        let (home, first) = Home::with_service(true).await;
        let ran = home.ran();
        if *moment == "gate" {
            home.hold();
            let mut app = SecondApp::does(&home, "start", None);
            home.a_start_waits().await;
            app.process.kill().unwrap();
            app.process.wait().unwrap();
            home.go_on();
        } else {
            let app = SecondApp::does(&home, "start", Some(moment));
            assert_eq!(app.done().await, "", "{moment}: it was not killed");
        }
        home.none_runs().await;
        assert_eq!(home.ran(), ran, "{moment}: it ran");
        home.the_list_after(&first, moment, "stopped");
        drop(first);

        // What the next app does at its start, and what the user does then.
        let next = provider(home.path());
        next.take_over().await.unwrap();
        home.none_runs().await;
        act(&next, "start").await.unwrap();
        home.one_runs(&next, "v1").await;
        act(&next, "stop").await.unwrap();
        home.none_runs().await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// The user stops the service.
    Stop,
    /// The same, and the deploy sees nothing of it but the wish.
    OnlyTheWish,
    /// The new version does not start, and the one from before is started again.
    NoStart,
    /// Only the app closes.
    Close,
}

/// The user stops an update, or the app closes, before each single look of the update at the list.
/// Each write after a stop says "stopped", so no moment is left in which another wish is in the
/// list. A close changes no wish.
async fn a_stop_is_in_every_later_write_of_an_update() {
    // Without the gate only Windows could leave a program behind that no list has.
    let gates: &[bool] = if cfg!(windows) {
        &[true]
    } else {
        &[true, false]
    };
    let ended = NativeError::StopRequested.to_string();
    for &gate in gates {
        let home = Home::empty();
        let mut p = provider(home.path());
        if !gate {
            Arc::get_mut(&mut p).unwrap().set_gate(Gate::Without);
        }
        act(&p, "v1").await.unwrap();
        for end in [End::Stop, End::OnlyTheWish, End::NoStart, End::Close] {
            // The point where the new version fails is one of the gate.
            if end == End::NoStart && !gate {
                continue;
            }
            let (mut came_back, mut confirmed) = (0, 0);
            for moment in 1.. {
                act(&p, "start").await.unwrap();
                let what = format!("gate {gate}, {end:?} before look {moment}");
                let did = update_until(&p, &home, end, moment).await;
                let is_over = did.looks < moment;
                let wanted = match end == End::Close || is_over {
                    true => "running",
                    false => "stopped",
                };
                for (wish, is_open) in &did.writes {
                    assert_eq!(wish, wanted, "{what}: {did:?}");
                    assert!(wanted == "running" || !is_open, "{what}: {did:?}");
                }
                match (end, &*did.error) {
                    // The entry of before comes back, and that version starts and is confirmed.
                    (End::NoStart, NO_START) => assert!(did.recovery >= Some(3), "{what}: {did:?}"),
                    (End::Stop | End::Close, error) if !is_over && error == ended => {
                        // The start was noted, and then the entry of before came back.
                        came_back += usize::from(did.writes.len() >= 2);
                    }
                    (End::Stop | End::Close | End::OnlyTheWish, "") => {
                        assert!(!did.writes.is_empty(), "{what}: it wrote nothing");
                        confirmed += usize::from(!is_over);
                    }
                    _ => panic!("{what}: {did:?}"),
                }
                if is_over {
                    break;
                }
            }
            let what = format!("gate {gate}, {end:?}: {came_back}, {confirmed}");
            assert_eq!(confirmed > 0, end != End::NoStart, "{what}");
            // Without the gate nothing is noted before the program runs.
            let ends_it = matches!(end, End::Stop | End::Close);
            assert_eq!(came_back > 0, gate && ends_it, "{what}");
        }
        act(&p, "stop").await.unwrap();
        home.none_runs().await;
    }
}

/// Why the new version does not start in [`End::NoStart`].
const NO_START: &str = "it does not start";

/// What was written, each with whether a confirmation would make it "running".
type Wishes = Vec<(String, bool)>;

#[derive(Debug, Default)]
struct Update {
    /// How often it looked at the list.
    looks: usize,
    /// What it wrote after the moment, or all when it did not come so far.
    writes: Wishes,
    /// How much it wrote after its new version did not start.
    recovery: Option<usize>,
    /// What it answered.
    error: String,
}

/// An update that ends before its look number `moment`.
async fn update_until(p: &Arc<NativeProvider>, home: &Home, end: End, moment: usize) -> Update {
    let spec = version("v2");
    let (cancel, by_user) = (spec.cancel.clone(), Arc::clone(&spec.stopped_by_user));
    let seen: Arc<Mutex<Update>> = Arc::default();
    let (sees, list) = (Arc::clone(&seen), home.path().join("native/state.json"));
    let mut fails = end == End::NoStart;
    let held = lock(p).await.unwrap();
    set_hook(Some(Box::new(move |point| {
        let mut sees = sees.lock().unwrap();
        match point {
            "look at the list" => {
                sees.looks += 1;
                if sees.looks == moment {
                    sees.writes.clear();
                    by_user.store(end != End::Close, Ordering::SeqCst);
                    if matches!(end, End::Stop | End::Close) {
                        cancel.cancel();
                    }
                }
            }
            "written state.json" => {
                let list: serde_json::Value =
                    serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
                let entry = &list["entries"][SLUG];
                let is_open = entry.get("wantedWhenStarted").is_some();
                let wish = entry["desired"].as_str().unwrap().to_owned();
                sees.writes.push((wish, is_open));
                if let Some(writes) = &mut sees.recovery {
                    *writes += 1;
                }
            }
            // The first one is the new version.
            "noted demo" if std::mem::take(&mut fails) => {
                sees.recovery = Some(0);
                return Err(std::io::Error::other(NO_START));
            }
            _ => {}
        }
        Ok(())
    })));
    let done = p.deploy(&held, &spec, None).await;
    set_hook(None);
    let mut seen = std::mem::take(&mut *seen.lock().unwrap());
    seen.error = done.err().map(|e| e.to_string()).unwrap_or_default();
    seen
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some(NODE) => return the_program(),
        Some(NATIVE_GATE_FLAG) => std::process::exit(the_gate()),
        _ => {}
    }
    // Before the name of the test, which a second app has from its test.
    if let Ok(role) = std::env::var(ROLE) {
        return second_app(&role);
    }
    macro_rules! tests {
        ($($test:ident),* $(,)?) => {{
            if let Ok(name) = std::env::var(TEST) {
                std::thread::spawn(|| {
                    std::thread::sleep(MOST);
                    eprintln!("the test takes longer than {MOST:?}");
                    std::process::exit(1);
                });
                let on = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                match &*name {
                    $(stringify!($test) => on.block_on($test()),)*
                    _ => panic!("no test {name}"),
                }
                return;
            }
            [$(stringify!($test)),*]
        }};
    }
    let tests = tests!(
        a_stop_during_a_start_wins,
        a_removal_during_a_start_leaves_nothing,
        an_update_against_a_stop_of_a_second_app_has_one_winner,
        two_starts_make_one_program,
        an_app_that_is_killed_during_a_start_leaves_nothing_behind,
        a_first_start_that_is_killed_is_not_made_up_for,
        a_service_that_was_wanted_stays_wanted_when_the_app_is_killed,
        a_stop_is_in_every_later_write_of_an_update,
    );
    // Each test is a process with its own folders and waits most of its time, so all run at once.
    let started: Vec<_> = tests
        .iter()
        .map(|name| {
            println!("case {name}");
            let signs = tempfile::tempdir().unwrap();
            let mut test = Command::new(std::env::current_exe().unwrap());
            let test = test.env(TEST, name).env(SIGNS, signs.path()).spawn();
            (name, signs, test.unwrap())
        })
        .collect();
    let mut passed = 0;
    for (name, _signs, mut test) in started {
        let passes = test.wait().unwrap().success();
        println!("test {name} ... {}", if passes { "ok" } else { "FAILED" });
        passed += usize::from(passes);
    }
    let failed = tests.len() - passed;
    println!("native_races: {passed} passed; {failed} failed");
    std::process::exit(i32::from(failed > 0));
}
