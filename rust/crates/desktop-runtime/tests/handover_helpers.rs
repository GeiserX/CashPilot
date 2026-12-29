//! Which old programs a takeover may stop, and which it must leave alone.

mod support;

use cashpilot_desktop_runtime::handover::Stop;
use cashpilot_desktop_runtime::handover::helpers::{OldHelper, old_helpers, stop_old_helpers};
use cashpilot_desktop_runtime::handover::old_vm::{GuardState, VmHost, guard_state, notice};
use cashpilot_desktop_runtime::handover::texts;
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_runtime::takeover::{
    CallerRole, Clock, HelperRegistrar, ObservedProcessRole, ProcIdentity, ProcProbe, ProcessTable,
    RewriteResult, StopSignal, TakeoverContext, record_self_process, run_check,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use support::*;

const OLD: &str = "/Applications/CashPilot Desktop.app/Contents/MacOS/CashPilot Desktop";
const OWN: &str = "/Applications/New/cashpilot-desktop";
const PID: u32 = 41;

type Processes = BTreeMap<u32, ProcProbe>;
type AtLook = dyn Fn(u32, &mut Processes) + Send + Sync;
type AtSignal = dyn Fn(u32, StopSignal, &mut Processes) + Send + Sync;

/// Processes that a test changes at each look (`change`) and at each signal (`signalled`).
struct Table {
    live: Mutex<Processes>,
    looks: Mutex<u32>,
    /// How each look was asked for.
    asked: Mutex<Vec<&'static str>>,
    signals: Mutex<Vec<(u32, StopSignal)>>,
    change: Box<AtLook>,
    signalled: Box<AtSignal>,
    /// The system names another account as the owner of these.
    of_others: Vec<u32>,
    /// What other accounts run.
    elsewhere: Vec<(u32, String)>,
    /// What every command line starts with.
    called: Option<String>,
    /// The folder variables that only a second question gives, one answer after the other. The
    /// last one stays.
    folder_env: Mutex<Vec<Option<BTreeMap<String, String>>>>,
    /// The processes that this was asked about, by ID and start.
    env_asked: Mutex<Vec<(u32, i64)>>,
    /// The sign-in of every process here, and the one of this program.
    sign_ins: (Option<u64>, Option<u64>),
}

impl Table {
    fn new(live: impl IntoIterator<Item = (u32, ProcProbe)>) -> Self {
        Self {
            live: Mutex::new(live.into_iter().collect()),
            looks: Mutex::new(0),
            asked: Mutex::default(),
            signals: Mutex::default(),
            change: Box::new(|_, _| {}),
            signalled: Box::new(|pid, _, live| {
                live.remove(&pid);
            }),
            of_others: Vec::new(),
            elsewhere: Vec::new(),
            called: None,
            folder_env: Mutex::default(),
            env_asked: Mutex::default(),
            sign_ins: (Some(0x1_0002), Some(0x1_0002)),
        }
    }
    fn signals(&self) -> Vec<(u32, StopSignal)> {
        self.signals.lock().unwrap().clone()
    }
    fn answer(&self, how: &'static str, pid: u32) -> ProcProbe {
        self.asked.lock().unwrap().push(how);
        let mut looks = self.looks.lock().unwrap();
        *looks += 1;
        let mut live = self.live.lock().unwrap();
        (self.change)(*looks, &mut live);
        live.get(&pid).cloned().unwrap_or(ProcProbe::Gone)
    }
}

impl ProcessTable for Table {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(self.live.lock().unwrap().keys().copied().collect())
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        self.answer("search", pid)
    }
    fn probe_alone(&self, pid: u32) -> ProcProbe {
        self.answer("alone", pid)
    }
    fn look(&self, pid: u32) -> ProcProbe {
        self.answer("look", pid)
    }
    fn is_of_another_account(&self, pid: u32) -> bool {
        self.of_others.contains(&pid)
    }
    fn folder_env(&self, pid: u32, start: i64) -> Option<BTreeMap<String, String>> {
        self.env_asked.lock().unwrap().push((pid, start));
        let mut answers = self.folder_env.lock().unwrap();
        if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers.first().cloned().flatten()
        }
    }
    fn sign_in_of(&self, _: u32, _: i64) -> Option<u64> {
        self.sign_ins.0
    }
    fn own_sign_in(&self) -> Option<u64> {
        self.sign_ins.1
    }
    fn called_as(&self, _: u32) -> Option<String> {
        self.called.clone()
    }
    fn of_other_accounts(&self, wanted: &dyn Fn(&str) -> bool) -> Vec<(u32, String)> {
        let mut found = self.elsewhere.clone();
        found.retain(|(_, name)| wanted(name));
        found
    }
    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        self.signals.lock().unwrap().push((pid, sig));
        (self.signalled)(pid, sig, &mut self.live.lock().unwrap());
        Ok(())
    }
}

#[derive(Default)]
struct Registration(Option<String>);

impl HelperRegistrar for Registration {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(self.0.clone())
    }
    fn rewrite_in_place(&self, _: &str, _: &[String], _: bool) -> Result<RewriteResult, String> {
        panic!("the look at the processes changed the registration")
    }
}

/// A Windows computer, by the folders and tasks it has. `None` cannot be read.
#[derive(Default)]
struct Windows {
    folders: Vec<(&'static str, Option<bool>)>,
    task: Option<bool>,
    /// Another program than the guard.
    task_starts: &'static str,
    program_is_a_folder: bool,
}

impl VmHost for Windows {
    fn folder_exists(&self, path: &str) -> Result<bool, String> {
        match self.folders.iter().find(|(name, _)| *name == path) {
            Some((_, exists)) => exists.ok_or_else(|| "access denied".to_owned()),
            None => Ok(false),
        }
    }
    fn task_exists(&self, name: &str) -> Result<bool, String> {
        assert_eq!(name, r"CashPilot\VMGuard");
        self.task.ok_or_else(|| "access denied".to_owned())
    }
    fn is_file(&self, path: &str) -> Result<bool, String> {
        Ok(self.folder_exists(path)? && !self.program_is_a_folder)
    }
    fn task_program(&self, _: &str) -> Result<Option<String>, String> {
        Ok(self.task.ok_or("access denied")?.then(|| {
            let other = self.task_starts;
            if other.is_empty() { GUARD } else { other }.to_owned()
        }))
    }
}

const VM: &str = r"C:\ProgramData\CashPilot";
const GUARD: &str = r"C:\ProgramData\CashPilot\guard\CashPilot-guard.exe";

fn with_vm() -> Windows {
    Windows {
        folders: vec![
            (VM, Some(true)),
            (r"C:\ProgramData\CashPilot\guard", Some(true)),
            (GUARD, Some(true)),
        ],
        task: Some(true),
        ..Windows::default()
    }
}

struct Ticks(Mutex<u64>);

impl Clock for Ticks {
    fn now_rfc3339(&self) -> String {
        "2026-12-23T10:11:12Z".to_owned()
    }
    fn now_ms(&self) -> u64 {
        *self.0.lock().unwrap()
    }
    fn sleep(&self, dur: Duration) {
        *self.0.lock().unwrap() += u64::try_from(dur.as_millis()).unwrap();
    }
}

struct Case<'a> {
    os: TargetOs,
    app: &'a Path,
    table: &'a Table,
    registration: Registration,
    host: Windows,
    stop_and_poll: Option<[Duration; 2]>,
}

impl<'a> Case<'a> {
    fn new(app: &'a Path, table: &'a Table) -> Self {
        Self {
            os: TargetOs::MacOs,
            app,
            table,
            registration: Registration(Some(OLD.to_owned())),
            host: Windows::default(),
            stop_and_poll: None,
        }
    }
    fn windows(app: &'a Path, table: &'a Table) -> Self {
        Self {
            os: TargetOs::Windows,
            ..Self::new(app, table)
        }
    }
    fn with<T>(&self, act: impl FnOnce(&TakeoverContext<'_>) -> T) -> T {
        let (env, keychain, clock) = (
            BTreeMap::new(),
            TestKeychain::default(),
            Ticks(Mutex::new(0)),
        );
        let mut ctx = TakeoverContext::new(
            CallerRole::Window,
            self.os,
            self.app,
            None,
            &env,
            10,
            Some(11),
            OWN,
            5_000,
            self.table,
            &self.registration,
            &keychain,
            &clock,
        )
        .with_vm_host(&self.host);
        if let Some([stop, poll]) = self.stop_and_poll {
            (ctx.stop_timeout, ctx.poll_interval) = (stop, poll);
        }
        act(&ctx)
    }
    fn find(&self) -> Result<Vec<OldHelper>, Stop> {
        self.with(old_helpers)
    }
    fn stop(&self) -> Result<Vec<u32>, (Stop, Vec<u32>)> {
        self.with(|ctx| {
            let found = old_helpers(ctx).map_err(|stop| (stop, Vec::new()))?;
            stop_old_helpers(ctx, &found)
        })
    }
}

fn daemon(folder: &Path) -> ProcIdentity {
    ProcIdentity {
        exe_path: OLD.to_owned(),
        start_time_ms: 1_000,
        role: ObservedProcessRole::Daemon,
        argv_known: true,
        data_dir: None,
        settings_dir_named: false,
        env_known: true,
        env_vars: BTreeMap::from([(
            "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
            folder.display().to_string(),
        )]),
    }
}

fn alive(id: ProcIdentity) -> ProcProbe {
    ProcProbe::Alive(id)
}

/// The record an old helper leaves in its folder.
fn record(app: &Path, exe: &str) {
    let text = format!(r#"{{"version":"2.3.0","exe":{exe:?},"pid":{PID},"started":1000}}"#);
    fs::write(app.join("helper-version"), text).unwrap();
}

/// The note a process of this version, which runs from [`OWN`], leaves in its folder.
fn note_ours(app: &Path, start: i64) {
    let run = app.join(".takeover.run");
    fs::create_dir_all(&run).unwrap();
    let list =
        format!(r#"{{"entries":[{{"pid":{PID},"startTimeMs":{start}}}],"knownExes":[{OWN:?}]}}"#);
    fs::write(run.join("3x-processes.json"), list).unwrap();
}

#[test]
fn a_helper_of_this_folder_is_found_and_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let table = Table::new([(PID, alive(daemon(tmp.path())))]);
    let case = Case::new(tmp.path(), &table);
    assert_eq!(case.find().unwrap().len(), 1);
    assert_eq!(table.signals(), [], "the look stopped it");
    assert_eq!(case.stop(), Ok(vec![PID]));
    assert_eq!(table.signals(), [(PID, StopSignal::Term)]);
    assert_eq!(case.find(), Ok(vec![]));
}

/// A search shares its time for programs that are just ending. The questions right before a
/// signal have their own, and nothing waits in a loop that asks again or under the lock of
/// the list.
#[test]
fn each_question_gets_the_time_that_fits_it() {
    let tmp = tempfile::tempdir().unwrap();
    let table = Table::new([(PID, alive(daemon(tmp.path())))]);
    let asked = || std::mem::take(&mut *table.asked.lock().unwrap());
    let case = Case::new(tmp.path(), &table);
    assert_eq!(case.find().unwrap().len(), 1);
    assert_eq!(asked(), ["search"]);
    note_ours(tmp.path(), 1_000);
    case.with(record_self_process).unwrap();
    assert_eq!(asked(), ["look"]);
    fs::remove_dir_all(tmp.path().join(".takeover.run")).unwrap();
    assert_eq!(case.stop(), Ok(vec![PID]));
    assert_eq!(asked(), ["search", "alone", "alone", "look"]);
}

/// The waits for a helper that does not end stop at their limits, also when the pause between
/// two looks does not fit into them.
#[test]
fn the_wait_for_a_helper_that_does_not_end_keeps_its_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let mut table = Table::new([(PID, alive(daemon(tmp.path())))]);
    table.signalled = Box::new(|_, _, _| {});
    let mut case = Case::new(tmp.path(), &table);
    case.stop_and_poll = Some([1_000, 300].map(Duration::from_millis));
    case.with(|ctx| {
        let found = old_helpers(ctx).unwrap();
        stop_old_helpers(ctx, &found).unwrap_err();
        assert_eq!(ctx.clock.now_ms(), 2_000);
    });
    assert_eq!(
        table.signals(),
        [(PID, StopSignal::Term), (PID, StopSignal::Kill)]
    );
}

/// Program, data folder, process ID and start time: without one of them nothing is stopped,
/// also when a record in the folder names exactly this process.
#[test]
fn a_part_of_the_proof_that_cannot_be_read_refuses_and_stops_nothing() {
    type Break = fn(&mut ProcIdentity);
    let parts: [(&str, Break); 4] = [
        ("start time", |id| id.start_time_ms = 0),
        ("data folder", |id| id.env_known = false),
        ("arguments", |id| id.argv_known = false),
        ("program", |id| id.exe_path = String::new()),
    ];
    let other = tempfile::tempdir().unwrap();
    for (part, break_it) in parts {
        let tmp = tempfile::tempdir().unwrap();
        record(tmp.path(), OLD);
        let mut id = daemon(tmp.path());
        break_it(&mut id);
        // A second helper that is proven must not be stopped either.
        let table = Table::new([(40, alive(daemon(tmp.path()))), (PID, alive(id))]);
        let (stop, stopped) = Case::new(tmp.path(), &table).stop().expect_err(part);
        assert!(stop.cause.contains(part), "{part}: {}", stop.cause);
        // A program without a name is never one to end.
        assert_eq!(
            stop.next.contains("launchctl bootout"),
            part != "program",
            "{part}: {}",
            stop.next
        );
        assert_eq!((table.signals(), stopped), (vec![], vec![]), "{part}");
    }
    // The same reading, and the folder is another one: left alone.
    let tmp = tempfile::tempdir().unwrap();
    record(tmp.path(), OLD);
    let table = Table::new([(PID, alive(daemon(other.path())))]);
    assert_eq!(Case::new(tmp.path(), &table).stop(), Ok(vec![]));
    assert_eq!(table.signals(), []);
}

/// Windows does not always give the environment of a process, and then its folder is not known.
/// The record in the folder does not make up for it.
#[test]
fn windows_refuses_a_helper_whose_folder_it_cannot_read() {
    let exe = r"C:\Users\u\AppData\Local\Programs\CashPilot Desktop\CashPilot Desktop.exe";
    let tmp = tempfile::tempdir().unwrap();
    record(tmp.path(), exe);
    let mut id = daemon(tmp.path());
    id.exe_path = exe.to_owned();
    id.env_known = false;
    id.env_vars.clear();
    let table = Table::new([(PID, alive(id.clone()))]);
    let mut case = Case::windows(tmp.path(), &table);
    case.registration = Registration(Some(exe.to_owned()));
    let (stop, _) = case.stop().unwrap_err();
    assert_eq!(table.signals(), []);
    for step in ["Task Scheduler", "Helper", "End"] {
        assert!(stop.next.contains(step), "{step}: {}", stop.next);
    }
    // After these steps the start goes on.
    table.live.lock().unwrap().clear();
    assert_eq!(case.find(), Ok(vec![]));

    // An earlier version ignores a folder argument, so that proves no folder either.
    for dir in [r"C:\other".to_owned(), tmp.path().display().to_string()] {
        id.data_dir = Some(dir);
        table.live.lock().unwrap().insert(PID, alive(id.clone()));
        assert!(case.stop().is_err());
        assert_eq!(table.signals(), []);
    }
}

/// The environment that only a second question gives counts like any other.
#[test]
fn a_folder_that_a_second_question_gives_proves_the_helper() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let names = |folder: &Path| Some(daemon(folder).env_vars);
    let mut id = daemon(tmp.path());
    (id.env_known, id.env_vars) = (false, BTreeMap::new());
    let table = Table::new([(PID, alive(id))]);
    let case = Case::new(tmp.path(), &table);
    assert!(case.find().is_err());
    *table.folder_env.lock().unwrap() = vec![names(other.path())];
    assert_eq!(case.stop(), Ok(vec![]));
    *table.folder_env.lock().unwrap() = vec![Some(BTreeMap::new())];
    assert!(case.find().is_err(), "no folder is named");
    *table.folder_env.lock().unwrap() = vec![names(tmp.path())];
    assert_eq!(case.stop(), Ok(vec![PID]));
}

/// That question can wait for a program that just starts. So it is only for one that can be an old
/// helper, and never for every program of the computer.
#[test]
fn only_a_program_that_can_be_a_helper_gets_the_second_question() {
    let tmp = tempfile::tempdir().unwrap();
    let mut id = daemon(tmp.path());
    (id.env_known, id.env_vars) = (false, BTreeMap::new());
    for (exe, asked) in [(OLD, vec![(PID, 1_000)]), ("/usr/bin/other", vec![])] {
        id.exe_path = exe.to_owned();
        let table = Table::new([(PID, alive(id.clone()))]);
        let found = Case::new(tmp.path(), &table).find();
        assert_eq!(found.is_err(), !asked.is_empty(), "{exe}: {found:?}");
        assert_eq!(*table.env_asked.lock().unwrap(), asked, "{exe}");
    }
}

/// One account can be signed in twice, and the same drive letter can be another share there. So the
/// same path proves nothing about a helper of another sign-in: it goes on, and the user reads how to
/// end it.
#[test]
fn a_helper_of_another_sign_in_goes_on() {
    let tmp = tempfile::tempdir().unwrap();
    let mut id = daemon(tmp.path());
    let folder = std::mem::take(&mut id.env_vars);
    id.env_known = false;
    let (ours, other) = (Some(0x1_0002), Some(0x2_0001));
    for (sign_ins, is_ours) in [
        ((ours, ours), true),
        ((other, ours), false),
        ((None, ours), false),
        ((ours, None), false),
        ((None, None), false),
    ] {
        let mut table = Table::new([(PID, alive(id.clone()))]);
        table.sign_ins = sign_ins;
        *table.folder_env.lock().unwrap() = vec![Some(folder.clone())];
        let stopped = Case::windows(tmp.path(), &table).stop();
        if is_ours {
            assert_eq!(stopped, Ok(vec![PID]), "{sign_ins:?}");
            continue;
        }
        let Err((stop, stopped)) = stopped else {
            panic!("{sign_ins:?}: the helper was stopped: {stopped:?}");
        };
        assert_eq!((stopped, table.signals()), (vec![], vec![]), "{sign_ins:?}");
        assert_eq!(*table.env_asked.lock().unwrap(), [], "{sign_ins:?}");
        let cause = "which data folder it uses cannot be read";
        assert!(stop.cause.contains(cause), "{}", stop.cause);
        for step in ["Task Scheduler", "Helper", "End"] {
            assert!(stop.next.contains(step), "{step}: {}", stop.next);
        }
    }
}

/// A drive can be there only for the session of the helper. Its folder is not "another one" then,
/// also when it does not look like this one.
#[test]
fn a_windows_helper_whose_folder_is_not_to_be_found_is_no_stranger() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = r"Q:\Only there\CashPilot Desktop";
    let table = Table::new([(PID, alive(daemon(Path::new(folder))))]);
    let (stop, stopped) = Case::windows(tmp.path(), &table).stop().unwrap_err();
    assert!(stop.cause.contains(folder), "{}", stop.cause);
    assert_eq!((stopped, table.signals()), (vec![], vec![]));
    // On the other systems a folder that is gone is another one, as before.
    let gone = daemon(&tmp.path().join("gone"));
    table.live.lock().unwrap().insert(PID, alive(gone));
    assert_eq!(Case::new(tmp.path(), &table).find(), Ok(vec![]));
}

/// The folder is asked for at the search, before the first stop of all, and once more directly
/// before the signal. A change at any of them stops nothing.
#[test]
fn a_folder_that_changes_before_the_signal_stops_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let names = |folder: &Path| Some(daemon(folder).env_vars);
    let mut id = daemon(tmp.path());
    (id.env_known, id.env_vars) = (false, BTreeMap::new());
    for same_before in [1, 2] {
        for now in [None, names(other.path())] {
            let table = Table::new([(PID, alive(id.clone()))]);
            let mut answers = vec![names(tmp.path()); same_before];
            answers.push(now);
            *table.folder_env.lock().unwrap() = answers;
            let stopped = Case::new(tmp.path(), &table).stop();
            assert!(stopped.is_err(), "{same_before}: {stopped:?}");
            assert_eq!(table.signals(), [], "{same_before}");
            let asked = table.env_asked.lock().unwrap().clone();
            assert_eq!(asked, vec![(PID, 1_000); same_before + 1]);
        }
    }
}

/// Real processes of a Windows computer. Each one plays the background helper of 2.3.0, which
/// has no folder in its arguments.
#[cfg(windows)]
mod on_windows {
    use super::*;
    use cashpilot_desktop_runtime::takeover::{OsProcessTable, SystemClock};
    use cashpilot_desktop_runtime::trace;
    use std::io::BufRead;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    const FOLDER: &str = "CASHPILOT_DESKTOP_DATA_DIR";

    /// One program of the computer. Only its role is made up.
    ///
    /// Trial branch: the last part says whether a question about this one process has its own
    /// second, as in the product. Without it all questions share one, as in the tests.
    struct OneHelper(u32, OsProcessTable, bool);

    impl OneHelper {
        fn as_helper(probe: ProcProbe) -> ProcProbe {
            match probe {
                ProcProbe::Alive(id) => ProcProbe::Alive(ProcIdentity {
                    role: ObservedProcessRole::Daemon,
                    ..id
                }),
                other => other,
            }
        }
    }

    impl ProcessTable for OneHelper {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![self.0])
        }
        fn probe(&self, pid: u32) -> ProcProbe {
            Self::as_helper(self.1.probe(pid))
        }
        fn probe_alone(&self, pid: u32) -> ProcProbe {
            if self.2 {
                return Self::as_helper(self.1.probe_alone(pid));
            }
            self.probe(pid)
        }
        fn look(&self, pid: u32) -> ProcProbe {
            if self.2 {
                return Self::as_helper(self.1.look(pid));
            }
            self.probe(pid)
        }
        fn folder_env(&self, pid: u32, start: i64) -> Option<BTreeMap<String, String>> {
            self.1.folder_env(pid, start)
        }
        fn sign_in_of(&self, pid: u32, start: i64) -> Option<u64> {
            self.1.sign_in_of(pid, start)
        }
        fn own_sign_in(&self) -> Option<u64> {
            self.1.own_sign_in()
        }
        fn signal(&self, _: u32, _: StopSignal) -> Result<(), String> {
            panic!("a signal without a proof")
        }
        fn signal_verified(
            &self,
            pid: u32,
            expected: &ProcIdentity,
            sig: StopSignal,
        ) -> Result<(), String> {
            self.1.signal_verified(pid, expected, sig)
        }
    }

    /// A program that runs for a while. The computer can name another one, for example a program
    /// for another processor.
    fn program() -> String {
        std::env::var("CASHPILOT_TEST_WAITING_PROGRAM").unwrap_or_else(|_| "ping.exe".to_owned())
    }

    fn start(program: &str, folders: &[(&str, &Path)]) -> Child {
        let mut command = Command::new(program);
        command
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .env_remove(FOLDER);
        for (key, folder) in folders {
            command.env(key, folder);
        }
        command.spawn().unwrap()
    }

    /// What the search says about the helper, what the stop does, and whether it still runs.
    fn judged(app: &Path, mut child: Child) -> (Result<usize, Stop>, bool, bool) {
        let table = OneHelper(child.id(), OsProcessTable::new(), false);
        let ProcProbe::Alive(id) = table.probe(child.id()) else {
            panic!("the helper does not run");
        };
        assert!(id.argv_known && !id.env_known, "{id:?}");
        let (env, keychain, clock) = (
            BTreeMap::new(),
            TestKeychain::default(),
            Ticks(Mutex::new(0)),
        );
        let (registration, host) = (Registration(Some(id.exe_path)), Windows::default());
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Windows,
            app,
            None,
            &env,
            10,
            Some(11),
            r"C:\Tools\new\cashpilot-desktop.exe",
            5_000,
            &table,
            &registration,
            &keychain,
            clock_of(std::env::var_os("PROBE_REAL_CLOCK").is_some(), &clock),
        )
        .with_vm_host(&host);
        let _ = trace::take();
        let found = old_helpers(&ctx);
        let stop = found.as_ref().map(|found| stop_old_helpers(&ctx, found));
        eprintln!("judged {}: found {found:?}\n  stop {stop:?}", child.id());
        for step in trace::take() {
            eprintln!("  {step}");
        }
        let stopped = stop.is_ok_and(|stop| stop == Ok(vec![child.id()]));
        let runs = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        child.wait().unwrap();
        (found.map(|found| found.len()), stopped, runs)
    }

    /// How a round asks. `own_looks`: see [`OneHelper`]. `real_clock`: the clock of the product,
    /// which waits, and not the one of the tests, which only counts.
    #[derive(Clone, Copy)]
    struct Way {
        own_looks: bool,
        real_clock: bool,
    }

    fn clock_of(real: bool, ticks: &Ticks) -> &dyn Clock {
        if real { &SystemClock } else { ticks }
    }

    /// What one search and stop came to: which function gave the final answer, and everything it
    /// went by.
    struct Tried {
        stopped: bool,
        last: String,
        steps: Vec<String>,
        starts: Vec<i64>,
    }

    fn try_once(app: &Path, pid: u32, way: Way) -> Tried {
        let table = OneHelper(pid, OsProcessTable::new(), way.own_looks);
        let exe = match table.probe(pid) {
            ProcProbe::Alive(id) => id.exe_path,
            other => {
                return Tried {
                    stopped: false,
                    last: format!("the first look: {other:?}"),
                    steps: trace::take(),
                    starts: vec![],
                };
            }
        };
        let (env, keychain, clock) = (
            BTreeMap::new(),
            TestKeychain::default(),
            Ticks(Mutex::new(0)),
        );
        let (registration, host) = (Registration(Some(exe)), Windows::default());
        let ctx = TakeoverContext::new(
            CallerRole::Window,
            TargetOs::Windows,
            app,
            None,
            &env,
            10,
            Some(11),
            r"C:\Tools\new\cashpilot-desktop.exe",
            5_000,
            &table,
            &registration,
            &keychain,
            clock_of(way.real_clock, &clock),
        )
        .with_vm_host(&host);
        let _ = trace::take();
        let found = match old_helpers(&ctx) {
            Ok(found) => found,
            Err(stop) => {
                return Tried {
                    stopped: false,
                    last: format!("FINAL old_helpers (the first search): {}", stop.cause),
                    steps: trace::take(),
                    starts: vec![],
                };
            }
        };
        let starts = found.iter().map(|one| one.process.start_time_ms).collect();
        let result = stop_old_helpers(&ctx, &found);
        let mut steps = trace::take();
        let last = steps.pop().unwrap_or_default();
        Tried {
            stopped: !found.is_empty() && result == Ok(vec![pid]),
            last: format!("{last} [found {}]", found.len()),
            steps,
            starts,
        }
    }

    #[derive(Clone, Copy)]
    enum Settled {
        /// Nothing is waited for but this many milliseconds.
        After(u64),
        /// The program has written its first line.
        Wrote,
        /// This many programs are started together and each is judged after this many seconds.
        Batch(usize, u64),
    }

    /// Without the process ID, the numbers and the places, so equal answers count together.
    fn kind(text: &str) -> String {
        let text = text.split(" [found").next().unwrap_or(text);
        let mut out = String::new();
        for c in text.chars() {
            match (c.is_ascii_digit(), out.ends_with('#')) {
                (true, true) => {}
                (true, false) => out.push('#'),
                (false, _) => out.push(c),
            }
        }
        out
    }

    /// One way to start and to ask. Prints every run, and the counts at the end.
    fn round(name: &str, app: &Path, roaming: &Path, runs: usize, way: Way, how: Settled) {
        let folders = [("APPDATA", roaming)];
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut retried: BTreeMap<String, usize> = BTreeMap::new();
        let mut ages: Vec<u128> = vec![];
        let mut done = 0;
        while done < runs {
            let mut children: Vec<(Instant, Child)> = vec![];
            let many = if let Settled::Batch(many, _) = how {
                many
            } else {
                1
            };
            for _ in 0..many.min(runs - done) {
                let from = Instant::now();
                let child = if matches!(how, Settled::Wrote) {
                    let mut child = Command::new(program())
                        .args(["-n", "60", "127.0.0.1"])
                        .stdout(Stdio::piped())
                        .env_remove(FOLDER)
                        .env("APPDATA", roaming)
                        .spawn()
                        .unwrap();
                    let mut said = String::new();
                    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
                    while said.trim().is_empty() {
                        said.clear();
                        assert_ne!(out.read_line(&mut said).unwrap(), 0, "it wrote nothing");
                    }
                    assert!(
                        from.elapsed() < Duration::from_secs(20),
                        "its text came late"
                    );
                    child
                } else {
                    start(&program(), &folders)
                };
                children.push((from, child));
            }
            match how {
                Settled::After(ms) if ms > 0 => std::thread::sleep(Duration::from_millis(ms)),
                Settled::Batch(_, seconds) => std::thread::sleep(Duration::from_secs(seconds)),
                _ => {}
            }
            for (from, mut child) in children {
                done += 1;
                let age = from.elapsed().as_millis();
                ages.push(age);
                let tried = try_once(app, child.id(), way);
                let runs = child.try_wait().unwrap().is_none();
                let answer = if tried.stopped {
                    "stopped"
                } else {
                    "NOT STOPPED"
                };
                println!(
                    "{name} #{done} age {age} ms: {answer}, runs {runs}, start {:?}: {}",
                    tried.starts, tried.last
                );
                *counts
                    .entry(format!("{answer}: {}", kind(&tried.last)))
                    .or_default() += 1;
                if !tried.stopped {
                    for step in &tried.steps {
                        println!("    {step}");
                        *counts
                            .entry(format!("  step: {}", step_kind(step)))
                            .or_default() += 1;
                    }
                    // What "Try again" does: the same search and stop, for the same program.
                    for wait in [0, 1_000] {
                        std::thread::sleep(Duration::from_millis(wait));
                        let again = try_once(app, child.id(), way);
                        let word = if again.stopped {
                            "stopped"
                        } else {
                            "NOT STOPPED"
                        };
                        println!("    again after {wait} ms: {word}: {}", again.last);
                        for step in again.steps.iter().filter(|_| !again.stopped) {
                            println!("        {step}");
                        }
                        *retried
                            .entry(format!("again after {wait} ms: {word}"))
                            .or_default() += 1;
                        if again.stopped {
                            break;
                        }
                    }
                }
                let _ = child.kill();
                child.wait().unwrap();
            }
        }
        ages.sort_unstable();
        println!(
            "TOTAL {name}: {runs} runs, age {} / {} / {} ms (least, middle, most)",
            ages[0],
            ages[ages.len() / 2],
            ages[ages.len() - 1]
        );
        for (what, count) in counts.iter().chain(&retried) {
            println!("TOTAL {name}:   {count} x {what}");
        }
    }

    fn step_kind(step: &str) -> String {
        let end = step.find([',', '(']).unwrap_or(step.len());
        kind(step.get(..end).unwrap_or(step))
    }

    /// Trial branch only: is a refusal there only right after the start of a program, or also for
    /// one that has run for a while? It prints and judges nothing.
    #[test]
    #[ignore = "a measurement"]
    fn how_the_stop_answers_by_the_age_of_the_program() {
        let roaming = tempfile::tempdir().unwrap();
        let app = roaming.path().join("CashPilot Desktop");
        fs::create_dir(&app).unwrap();
        let roaming = roaming.path();
        let cores = std::thread::available_parallelism().map_or(4, usize::from);
        println!("cores: {cores}");
        for (load, busy) in [("quiet", 0), ("busy", cores)] {
            let stop = AtomicBool::new(false);
            std::thread::scope(|scope| {
                for _ in 0..busy {
                    scope.spawn(|| {
                        while !stop.load(Ordering::Relaxed) {
                            std::hint::spin_loop();
                        }
                    });
                }
                // Also when a round fails, so that the other threads end.
                struct End<'a>(&'a AtomicBool);
                impl Drop for End<'_> {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::Relaxed);
                    }
                }
                let _end = End(&stop);
                for (clock, real_clock) in [("counting clock", false), ("REAL CLOCK", true)] {
                    let go = |name: &str, runs, own_looks, how| {
                        let name = format!("[{load}, {clock}] {name}");
                        let way = Way {
                            own_looks,
                            real_clock,
                        };
                        round(&name, &app, roaming, runs, way, how);
                    };
                    let at_once = Settled::After(0);
                    go("at once, shared second (the test)", 200, false, at_once);
                    go("at once, own second (the product)", 200, true, at_once);
                    for ms in [1, 5, 20, 50, 100] {
                        go(&format!("after {ms} ms"), 50, true, Settled::After(ms));
                    }
                    go("after its first text", 200, true, Settled::Wrote);
                    go("after 2 s", 200, true, Settled::Batch(20, 2));
                    go("after 30 s", 20, true, Settled::Batch(20, 30));
                }
            });
        }
    }

    #[test]
    fn a_helper_with_the_standard_folder_is_found_and_stopped() {
        let roaming = tempfile::tempdir().unwrap();
        let app = roaming.path().join("CashPilot Desktop");
        fs::create_dir(&app).unwrap();
        let helper = start(&program(), &[("APPDATA", roaming.path())]);
        assert_eq!(judged(&app, helper), (Ok(1), true, false));
    }

    #[test]
    fn a_helper_with_a_folder_of_its_own_is_judged_by_it() {
        let roaming = tempfile::tempdir().unwrap();
        let standard = roaming.path().join("CashPilot Desktop");
        let own = roaming.path().join("own");
        for folder in [&standard, &own] {
            fs::create_dir(folder).unwrap();
        }
        let helper = || start(&program(), &[("APPDATA", roaming.path()), (FOLDER, &own)]);
        assert_eq!(judged(&own, helper()), (Ok(1), true, false));
        // The helper of another folder goes on.
        assert_eq!(judged(&standard, helper()), (Ok(0), false, true));
        // One whose folder is not to be found goes on too, and the app does not start.
        let gone = roaming.path().join("gone");
        let (found, stopped, runs) = judged(&standard, start(&program(), &[(FOLDER, &gone)]));
        let stop = found.unwrap_err();
        assert!(stop.cause.contains("cannot be found"), "{}", stop.cause);
        assert_eq!((stopped, runs), (false, true));
    }

    /// A Windows folder can hold `Pilot` and `pilot`. The helper of the other one goes on. Where
    /// the parent does not tell them apart, both names are the same folder.
    #[test]
    fn a_folder_with_other_letters_is_told_by_what_it_is() {
        let parent = tempfile::tempdir().unwrap();
        let (sensitive, usual) = (parent.path().join("sensitive"), parent.path().join("usual"));
        for folder in [&sensitive, &usual] {
            fs::create_dir(folder).unwrap();
        }
        let set = Command::new("fsutil.exe")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&sensitive)
            .arg("enable")
            .output()
            .unwrap();
        assert!(
            set.status.success(),
            "NOTHING WAS TESTED: this Windows makes no folder case sensitive: {}{}",
            String::from_utf8_lossy(&set.stdout),
            String::from_utf8_lossy(&set.stderr)
        );
        let names = |parent: &Path| (parent.join("Pilot"), parent.join("pilot"));
        let (large, small) = names(&sensitive);
        fs::create_dir(&large).unwrap();
        fs::create_dir(&small).expect("NOTHING WAS TESTED: the two folders are one");
        assert_eq!(
            judged(&large, start(&program(), &[(FOLDER, &small)])),
            (Ok(0), false, true)
        );
        assert_eq!(
            judged(&small, start(&program(), &[(FOLDER, &small)])),
            (Ok(1), true, false)
        );
        let (large, small) = names(&usual);
        fs::create_dir(&large).unwrap();
        assert_eq!(
            judged(&large, start(&program(), &[(FOLDER, &small)])),
            (Ok(1), true, false)
        );
    }

    /// The environment of a 32-bit program is not read. Its folder is this one, and still nothing
    /// is stopped.
    #[test]
    fn a_helper_whose_environment_cannot_be_read_blocks_and_goes_on() {
        let roaming = tempfile::tempdir().unwrap();
        let app = roaming.path().join("CashPilot Desktop");
        fs::create_dir(&app).unwrap();
        let windows = std::env::var("SystemRoot").unwrap();
        let ping = format!(r"{windows}\SysWOW64\PING.EXE");
        let helper = start(&ping, &[("APPDATA", roaming.path())]);
        let (found, stopped, runs) = judged(&app, helper);
        let stop = found.unwrap_err();
        assert!(
            stop.cause
                .contains("which data folder it uses cannot be read"),
            "{}",
            stop.cause
        );
        assert_eq!((stopped, runs), (false, true));
    }
}

/// Between the look and the stop the process is read again.
#[test]
fn a_process_that_changed_before_the_stop_is_not_stopped() {
    type Change = fn(&mut ProcIdentity);
    let changes: [(&str, Change); 5] = [
        ("program", |id| id.exe_path = "/usr/bin/other".to_owned()),
        ("folder", |id| {
            let _ = id
                .env_vars
                .insert("CASHPILOT_DESKTOP_DATA_DIR".to_owned(), "/".to_owned());
        }),
        ("folder not readable", |id| id.env_known = false),
        ("start time not readable", |id| id.start_time_ms = 0),
        ("another process with this ID", |id| {
            id.start_time_ms = 2_000
        }),
    ];
    for (name, change) in changes {
        let tmp = tempfile::tempdir().unwrap();
        let mut table = Table::new([(PID, alive(daemon(tmp.path())))]);
        // Look 1 finds it, look 2 is the one before the stop.
        table.change = Box::new(move |look, live| {
            if look == 2
                && let Some(ProcProbe::Alive(id)) = live.get_mut(&PID)
            {
                change(id);
                if name.starts_with("another process") {
                    id.exe_path = "/usr/bin/other".to_owned();
                }
            }
        });
        let result = Case::new(tmp.path(), &table).stop();
        assert_eq!(table.signals(), [], "{name}");
        if name.starts_with("another process") {
            assert_eq!(result, Ok(vec![]), "the old helper is gone");
        } else {
            let (stop, stopped) = result.expect_err(name);
            assert_eq!(
                (stop.reason, stopped),
                ("old_helper_alive", vec![]),
                "{name}"
            );
        }
    }
}

/// All helpers are read again before the first one is stopped.
#[test]
fn a_change_of_one_helper_stops_none_of_them() {
    let tmp = tempfile::tempdir().unwrap();
    let mut table = Table::new([40, PID].map(|pid| (pid, alive(daemon(tmp.path())))));
    // Looks 1 and 2 find them.
    table.change = Box::new(|look, live| {
        if look == 3
            && let Some(ProcProbe::Alive(id)) = live.get_mut(&PID)
        {
            id.env_known = false;
        }
    });
    let (_, stopped) = Case::new(tmp.path(), &table).stop().unwrap_err();
    assert_eq!((table.signals(), stopped), (vec![], vec![]));
}

/// The check before the force-stop is the same one.
#[test]
fn a_helper_that_ignores_the_stop_is_read_again_before_it_is_forced() {
    let tmp = tempfile::tempdir().unwrap();
    let mut table = Table::new([(PID, alive(daemon(tmp.path())))]);
    table.signalled = Box::new(|pid, sig, live| {
        if sig == StopSignal::Kill {
            live.remove(&pid);
        }
    });
    assert_eq!(Case::new(tmp.path(), &table).stop(), Ok(vec![PID]));
    assert_eq!(
        table.signals(),
        [(PID, StopSignal::Term), (PID, StopSignal::Kill)]
    );

    let mut table = Table::new([(PID, alive(daemon(tmp.path())))]);
    table.signalled = Box::new(|pid, _, live| {
        if let Some(ProcProbe::Alive(id)) = live.get_mut(&pid) {
            id.env_known = false;
        }
    });
    let (stop, _) = Case::new(tmp.path(), &table).stop().unwrap_err();
    assert_eq!(table.signals(), [(PID, StopSignal::Term)]);
    assert!(stop.cause.contains("data folder"), "{}", stop.cause);
}

#[test]
fn a_helper_that_is_started_again_ends_in_a_refusal() {
    let tmp = tempfile::tempdir().unwrap();
    let mut again = daemon(tmp.path());
    again.start_time_ms = 9_000;
    let mut table = Table::new([(PID, alive(daemon(tmp.path())))]);
    table.signalled = Box::new(move |pid, _, live| {
        live.remove(&pid);
        live.insert(pid + 1, alive(again.clone()));
    });
    let (stop, stopped) = Case::new(tmp.path(), &table).stop().unwrap_err();
    assert_eq!(stopped, [PID]);
    assert!(stop.cause.contains("runs again"), "{}", stop.cause);
}

#[test]
fn windows_and_other_programs_are_judged_by_their_folder_first() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    for (role, part) in [
        (ObservedProcessRole::Window, "window"),
        (ObservedProcessRole::Other, "another CashPilotClub program"),
        (ObservedProcessRole::Unknown, "arguments"),
    ] {
        let mut id = daemon(other.path());
        id.role = role;
        let table = Table::new([(PID, alive(id.clone()))]);
        assert_eq!(Case::new(tmp.path(), &table).find(), Ok(vec![]), "{part}");
        id.env_vars = daemon(tmp.path()).env_vars;
        table.live.lock().unwrap().insert(PID, alive(id));
        let stop = Case::new(tmp.path(), &table).find().expect_err(part);
        assert!(stop.cause.contains(part), "{}", stop.cause);
    }
}

#[test]
fn our_own_processes_are_known_by_their_id_and_start_time() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path();
    note_ours(app, 1_000);
    let mut ours = daemon(app);
    ours.exe_path = OWN.to_owned();
    let found = |id: &ProcIdentity| Case::new(app, &Table::new([(PID, alive(id.clone()))])).stop();
    assert_eq!(found(&ours), Ok(vec![]));
    // Our path alone does not say which version it is. An old helper says it itself.
    ours.start_time_ms = 1_001;
    let (stop, stopped) = found(&ours).unwrap_err();
    assert_eq!(stopped, [0; 0]);
    assert!(stop.cause.contains("of which version"), "{}", stop.cause);
    assert!(stop.next.contains("Free some room"), "{}", stop.next);
    assert!(stop.next.contains("Activity Monitor"), "{}", stop.next);
    record(app, OWN);
    assert_eq!(found(&ours), Ok(vec![PID]));
}

/// An update replaced, deleted or moved the program of a helper of this version that runs.
#[test]
fn a_helper_of_this_version_whose_program_an_update_took_away_does_not_block() {
    let tmp = tempfile::tempdir().unwrap();
    note_ours(tmp.path(), 1_000);
    let runs = |exe: &str| {
        let mut id = daemon(tmp.path());
        id.exe_path = exe.to_owned();
        alive(id)
    };
    let mut deleted = nameless();
    if let ProcProbe::Unreadable { start_time_ms, .. } = &mut deleted {
        *start_time_ms = Some(1_000);
    }
    for (os, probe) in [
        (TargetOs::MacOs, deleted.clone()),
        (TargetOs::Windows, deleted),
        (TargetOs::MacOs, runs("/Users/u/.Trash/cashpilot-desktop")),
        (TargetOs::Linux, runs(&format!("{OWN} (deleted)"))),
    ] {
        let table = Table::new([(PID, probe.clone())]);
        let mut case = Case::new(tmp.path(), &table);
        case.os = os;
        assert_eq!(case.stop(), Ok(vec![]), "{probe:?}");
        assert_eq!(table.signals(), []);
    }
    // The note names a process with another program: the note does not count.
    let table = Table::new([(PID, runs(OLD))]);
    assert_eq!(Case::new(tmp.path(), &table).find().unwrap().len(), 1);
}

/// It notes itself first, but this program can look before that.
#[test]
fn a_program_of_this_version_that_just_started_gets_a_moment_to_note_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let mut id = daemon(tmp.path());
    id.exe_path = OWN.to_owned();
    id.start_time_ms = 4_000;
    let mut table = Table::new([(PID, alive(id.clone()))]);
    let folder = tmp.path().to_owned();
    table.change = Box::new(move |look, _| {
        if look == 2 {
            note_ours(&folder, 4_000);
        }
    });
    assert_eq!(Case::new(tmp.path(), &table).stop(), Ok(vec![]));

    let silent = tempfile::tempdir().unwrap();
    id.env_vars = daemon(silent.path()).env_vars;
    let table = Table::new([(PID, alive(id))]);
    assert!(Case::new(silent.path(), &table).stop().is_err());
    assert_eq!(table.signals(), []);
}

/// What started this program has no right of its own to use the folder. An earlier version
/// that opened this one gets a moment to end.
#[test]
fn the_program_that_started_this_one_is_judged_like_every_other() {
    const PARENT: u32 = 11;
    let tmp = tempfile::tempdir().unwrap();
    let mut window = daemon(tmp.path());
    window.role = ObservedProcessRole::Window;
    let mut table = Table::new([(PARENT, alive(window))]);
    let stop = Case::new(tmp.path(), &table).find().unwrap_err();
    assert!(stop.cause.contains("window"), "{}", stop.cause);
    table.looks = Mutex::new(0);
    table.change = Box::new(|look, live| {
        if look == 3 {
            live.remove(&PARENT);
        }
    });
    assert_eq!(Case::new(tmp.path(), &table).find(), Ok(vec![]));
}

/// The process ID of the old helper went to another program, which even names this folder.
#[test]
fn a_program_that_got_the_id_of_the_old_helper_gets_no_signal() {
    let tmp = tempfile::tempdir().unwrap();
    record(tmp.path(), OLD);
    let mut other = daemon(tmp.path());
    other.exe_path = "/usr/local/bin/backup-tool".to_owned();
    for (start, blocks) in [(1_500, true), (90_000, false)] {
        other.start_time_ms = start;
        let table = Table::new([(PID, alive(other.clone()))]);
        let result = Case::new(tmp.path(), &table).stop();
        assert_eq!(result.is_err(), blocks, "{start}: {result:?}");
        assert_eq!(table.signals(), [], "{start}");
    }
}

/// The kernel gives only a name that the program can change. Its command line names it too.
#[test]
fn a_hidden_program_is_also_found_by_the_start_of_its_command_line() {
    let tmp = tempfile::tempdir().unwrap();
    for (called, blocks) in [
        (Some("/opt/x/cashpilot-desktop"), true),
        (Some("/usr/bin/other"), false),
        (None, false),
    ] {
        let mut table = Table::new([(PID, hidden("worker"))]);
        table.called = called.map(str::to_owned);
        let mut case = Case::new(tmp.path(), &table);
        case.os = TargetOs::Linux;
        assert_eq!(case.stop().is_err(), blocks, "{called:?}");
        assert_eq!(table.signals(), []);
    }
}

/// This very program, started again below by another name. It ends with its input.
#[test]
fn waits_for_the_end_of_its_input() {
    if std::env::var_os("CASHPILOT_TEST_WAIT").is_some() {
        println!("runs");
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
    }
}

/// Hold this from before a copy of this program is written until it was started. A program that
/// another test starts in that time holds the unfinished copy open for a moment, and Linux
/// does not start a file that is open for writing. A test that failed does not stop the others.
fn one_copy_at_a_time() -> MutexGuard<'static, ()> {
    static COPY: Mutex<()> = Mutex::new(());
    COPY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Start a copy of this program for the data folder `app`, and wait until it runs. Its output
/// stays open for as long as the reader is kept.
fn start_a_copy(
    program: &Path,
    app: &Path,
) -> (
    std::process::Child,
    std::io::BufReader<std::process::ChildStdout>,
) {
    use std::io::{BufRead, BufReader, Read};
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .args(["--exact", "waits_for_the_end_of_its_input", "--nocapture"])
        .env("CASHPILOT_TEST_WAIT", "1")
        .env("CASHPILOT_DESKTOP_DATA_DIR", app)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let runs = output
        .by_ref()
        .lines()
        .map_while(Result::ok)
        .any(|line| line.contains("runs"));
    assert!(runs, "{}", program.display());
    (child, output)
}

const THIS_SYSTEM: TargetOs = if cfg!(windows) {
    TargetOs::Windows
} else if cfg!(target_os = "macos") {
    TargetOs::MacOs
} else {
    TargetOs::Linux
};

/// Only this process of the computer, as the system describes it.
fn as_the_system_says(pid: u32) -> Table {
    use cashpilot_desktop_runtime::takeover::OsProcessTable;
    let system = OsProcessTable::new();
    assert!(!system.is_of_another_account(pid));
    let mut table = Table::new([(pid, system.probe(pid))]);
    table.called = system.called_as(pid);
    table
}

/// An update deletes the file of a program that still runs. That blocks nothing, unless the
/// program is an old CashPilot. It is known by the path it was started by and by the name of
/// its file, also after a rename and through a link. It gets no signal.
#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn a_program_whose_file_was_deleted_blocks_only_when_it_is_cashpilot() {
    const NAME: &str = "cashpilot-desktop";
    #[derive(Clone, Copy, PartialEq)]
    enum Named {
        File,
        Link,
    }
    struct Deleted {
        /// The file, and the link it is started through.
        file: &'static str,
        link: Option<&'static str>,
        /// What happens to the file before it is deleted.
        moved_to: Option<&'static str>,
        /// What the registration names.
        registered: Option<Named>,
        blocks: bool,
    }
    let plain = |file, blocks| Deleted {
        file,
        link: None,
        moved_to: None,
        registered: None,
        blocks,
    };
    let mut cases = vec![
        plain("some-tool", false),
        plain(NAME, true),
        plain("CashPilot Desktop", true),
        // Longer than the names that the kernel of macOS keeps.
        Deleted {
            link: Some("cp"),
            ..plain("cashpilot-desktop-darwin-universal", true)
        },
        Deleted {
            link: Some("cp"),
            ..plain(NAME, true)
        },
        Deleted {
            link: Some("tool"),
            ..plain("some-tool", false)
        },
    ];
    // Linux tells the path of the file as it is now, and not the link.
    if cfg!(target_os = "macos") {
        cases.extend([
            Deleted {
                moved_to: Some("old"),
                ..plain(NAME, true)
            },
            Deleted {
                link: Some("cp"),
                registered: Some(Named::Link),
                ..plain("some-tool", true)
            },
            Deleted {
                link: Some("cp"),
                registered: Some(Named::File),
                ..plain("a-tool-with-a-name-of-more-than-31-bytes", true)
            },
        ]);
    }
    for case in cases {
        let context = format!("{} through {:?}", case.file, case.link);
        let tmp = tempfile::tempdir().unwrap();
        let (app, bin) = (tmp.path().join("app"), tmp.path().join("bin"));
        fs::create_dir(&app).unwrap();
        fs::create_dir(&bin).unwrap();
        let mut file = bin.join(case.file);
        let alone = one_copy_at_a_time();
        fs::copy(std::env::current_exe().unwrap(), &file).unwrap();
        let mut start = file.clone();
        if let Some(link) = case.link {
            start = tmp.path().join(link);
            std::os::unix::fs::symlink(&file, &start).unwrap();
        }
        let (mut child, output) = start_a_copy(&start, &app);
        drop(alone);
        if let Some(name) = case.moved_to {
            fs::rename(&file, bin.join(name)).unwrap();
            file = bin.join(name);
        }
        fs::remove_file(&file).unwrap();
        fs::remove_dir(&bin).unwrap();

        let table = as_the_system_says(child.id());
        let result = {
            let mut look = Case::new(&app, &table);
            look.os = THIS_SYSTEM;
            look.registration = Registration(case.registered.map(|named| {
                let path = if named == Named::Link { &start } else { &file };
                path.display().to_string()
            }));
            look.stop()
        };
        drop(child.stdin.take());
        let _ = child.kill();
        child.wait().unwrap();
        drop(output);

        assert_eq!(table.signals(), [], "{context}");
        match result {
            Ok(stopped) => assert!(!case.blocks && stopped.is_empty(), "{context}: overlooked"),
            Err((stop, _)) => {
                assert!(case.blocks, "{context}: {}", stop.cause);
                assert!(
                    stop.cause.contains("still runs") || stop.cause.contains("is open"),
                    "{context}: {}",
                    stop.cause
                );
            }
        }
    }
}

/// Who downloads a new version beside the old one gets a number in its name. The window of the
/// old one still counts, and it gets no signal.
#[test]
fn a_second_download_of_the_program_is_known_by_its_name() {
    let tmp = tempfile::tempdir().unwrap();
    let mut id = daemon(tmp.path());
    id.role = ObservedProcessRole::Window;
    for (name, blocks) in [
        ("CashPilot-Desktop-windows-amd64 (1).exe", true),
        ("CashPilot-Desktop-windows-arm64(2).exe", true),
        ("CashPilot Desktop (12).exe", true),
        ("CashPilot Desktop (1)", true),
        ("CashPilot-Desktop-windows-amd64-setup (1).exe", false),
        ("CashPilot-Desktop-windows-amd64 (1)-setup.exe", false),
        ("CashPilot-Desktop-windows-amd64 (x).exe", false),
        ("CashPilot-Desktop-windows-amd64 ().exe", false),
        ("CashPilot-Desktop-windows-amd64 (1) (1).exe", false),
        ("cashpilot-desktop-exporter (1)", false),
        ("cashpilot-desktop-2", false),
        ("(1).exe", false),
    ] {
        for os in [TargetOs::Windows, TargetOs::MacOs, TargetOs::Linux] {
            let folder = if os == TargetOs::Windows {
                r"C:\Users\u\Downloads\"
            } else {
                "/home/u/Downloads/"
            };
            id.exe_path = format!("{folder}{name}");
            let table = Table::new([(PID, alive(id.clone()))]);
            let mut case = Case::new(tmp.path(), &table);
            case.os = os;
            case.registration = Registration::default();
            let result = case.stop();
            assert_eq!(result.is_err(), blocks, "{os:?} {name}: {result:?}");
            assert_eq!(table.signals(), [], "{os:?} {name}");
        }
    }
}

/// The same with a program that really runs. What the system tells after its file was renamed
/// differs, so that is only written to the log, past the capture of the test program.
#[test]
fn a_running_second_download_is_known_as_the_system_names_it() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("app");
    fs::create_dir(&app).unwrap();
    for (name, blocks) in [
        ("CashPilot-Desktop-windows-amd64 (1)", true),
        ("some-tool (1)", false),
    ] {
        let named = |name: &str| {
            tmp.path()
                .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
        };
        let file = named(name);
        let alone = one_copy_at_a_time();
        fs::copy(std::env::current_exe().unwrap(), &file).unwrap();
        let (mut child, output) = start_a_copy(&file, &app);
        drop(alone);
        let look = || {
            let table = as_the_system_says(child.id());
            let mut case = Case::new(&app, &table);
            case.os = THIS_SYSTEM;
            case.registration = Registration::default();
            let result = case.stop();
            assert_eq!(table.signals(), [], "{name}");
            let probe = table.live.lock().unwrap().values().next().cloned();
            (result, probe)
        };
        let (result, probe) = look();
        let renamed = fs::rename(&file, named("renamed"));
        let (_, after) = look();
        let path = |probe: &Option<ProcProbe>| match probe {
            Some(ProcProbe::Alive(id)) => id.exe_path.clone(),
            other => format!("{other:?}"),
        };
        let _ = writeln!(
            std::io::stderr(),
            "{THIS_SYSTEM:?}: {} was renamed ({renamed:?}); the system now names {}",
            path(&probe),
            path(&after),
        );
        drop(child.stdin.take());
        let _ = child.kill();
        child.wait().unwrap();
        drop(output);
        assert_eq!(result.is_err(), blocks, "{name}: {result:?}, {probe:?}");
    }
}

/// macOS does not tell the case of a file name apart, and its kernel cuts the name.
#[test]
fn the_cut_name_of_a_registered_program_counts_in_any_case() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, blocks) in [
        ("a-tool-with-a-name-of-more-than", true),
        ("a-tool-with-a-name-of-more-thaN", true),
        ("a-tool-with-a-name-of-more-tha", false),
    ] {
        let mut table = Table::new([(PID, hidden("/opt/bin/cp"))]);
        table.called = Some(name.to_owned());
        let mut case = Case::new(tmp.path(), &table);
        case.registration = Registration(Some(
            "/opt/tools/A-Tool-with-a-name-of-more-than-31-bytes".to_owned(),
        ));
        let result = case.stop();
        assert_eq!(result.is_err(), blocks, "{name}: {result:?}");
        assert_eq!(table.signals(), []);
    }
}

/// The note of this version finds its helper also when it was started through a link.
#[test]
fn a_helper_of_this_version_started_through_a_link_does_not_block_after_its_update() {
    let tmp = tempfile::tempdir().unwrap();
    note_ours(tmp.path(), 1_000);
    for (name, blocks) in [("cashpilot-desktop", false), ("CashPilot Desktop", true)] {
        let mut table = Table::new([(
            PID,
            ProcProbe::Unreadable {
                exe_path: Some("/usr/local/bin/cp".to_owned()),
                start_time_ms: Some(1_000),
                reason: "no such file".to_owned(),
            },
        )]);
        table.called = Some(name.to_owned());
        let result = Case::new(tmp.path(), &table).stop();
        assert_eq!(result.is_err(), blocks, "{name}: {result:?}");
        assert_eq!(table.signals(), []);
    }
}

/// Anybody's program can have the name of a release. It gets no signal, and the user reads
/// which one it is and how to end it. A path that CashPilot noted proves it.
#[test]
fn a_program_that_only_has_the_name_of_cashpilot_gets_no_signal() {
    for (os, exe) in [
        (TargetOs::MacOs, OLD),
        (TargetOs::MacOs, "/usr/local/bin/cashpilot-desktop"),
        (TargetOs::Linux, "/home/u/CashPilot-Desktop-linux-amd64"),
        (TargetOs::Windows, r"C:\Tools\CashPilot Desktop.exe"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut id = daemon(tmp.path());
        id.exe_path = exe.to_owned();
        if os == TargetOs::Windows {
            // On a Unix computer the folder of the test is no Windows path.
            id.env_known = cfg!(windows);
        }
        let table = Table::new([(PID, alive(id))]);
        let mut case = Case::new(tmp.path(), &table);
        case.os = os;
        case.registration = Registration::default();
        let (stop, stopped) = case.stop().expect_err(exe);
        assert_eq!((table.signals(), stopped), (vec![], vec![]), "{exe}");
        let who = format!("{exe} (process {PID})");
        assert!(stop.cause.contains(&who), "{}", stop.cause);
        assert_eq!(stop.next, texts::end_the_old_helper(os));
        if cfg!(windows) == (os == TargetOs::Windows) {
            assert!(stop.cause.contains("only its name"), "{}", stop.cause);
            case.registration = Registration(Some(exe.to_owned()));
            assert_eq!(case.stop(), Ok(vec![PID]), "{exe}");
        }
    }
}

#[test]
fn only_the_names_and_paths_of_an_old_version_are_looked_at() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path();
    let found = |exe: &str, case: &dyn Fn(&mut Case<'_>)| {
        let mut id = daemon(app);
        id.exe_path = exe.to_owned();
        let table = Table::new([(PID, alive(id))]);
        let mut case_ = Case::new(app, &table);
        case_.registration = Registration::default();
        case(&mut case_);
        case_.find().unwrap().len()
    };
    let none = |_: &mut Case<'_>| {};
    for exe in [
        "/usr/bin/cashpilot-worker",
        "/usr/bin/bash",
        "/tmp/CashPilot-Desktop-windows-amd64-setup.exe",
        "/usr/bin/cashpilot-desktop-exporter",
        "/usr/bin/cashpilot-desktop-linux-exporter",
        "/usr/bin/cashpilot-deskt",
    ] {
        assert_eq!(found(exe, &none), 0, "{exe}");
    }
    // Linux cuts the name in the kernel, never the name of a file.
    let linux = |case: &mut Case<'_>| case.os = TargetOs::Linux;
    assert_eq!(found("/usr/bin/cashpilot-deskt", &linux), 0);
    // A renamed program is known by the registration, the record or the unfinished takeover.
    let renamed = "/opt/renamed";
    assert_eq!(found(renamed, &none), 0);
    assert_eq!(
        found(renamed, &|case| {
            case.registration = Registration(Some(renamed.to_owned()));
        }),
        1
    );
    record(app, renamed);
    assert_eq!(found(renamed, &none), 1);
    fs::remove_file(app.join("helper-version")).unwrap();
    fs::create_dir(app.join(".takeover.run")).unwrap();
    fs::write(
        app.join(".takeover.run/fenced-from.json"),
        format!("[{renamed:?}]"),
    )
    .unwrap();
    assert_eq!(found(renamed, &none), 1);
}

fn hidden(name: &str) -> ProcProbe {
    ProcProbe::Unreadable {
        exe_path: Some(name.to_owned()),
        start_time_ms: None,
        reason: "access denied".to_owned(),
    }
}

/// The guard keeps the VM off the home network, so it survives every takeover, and it does
/// not block one. A normal account sees only its file name.
#[test]
fn the_guard_of_the_old_vm_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let mut seen_by_an_admin = daemon(tmp.path());
    seen_by_an_admin.exe_path = GUARD.to_owned();
    seen_by_an_admin.role = ObservedProcessRole::Other;
    seen_by_an_admin.env_known = false;
    let unread = Windows {
        folders: vec![(VM, None), (r"C:\ProgramData\CashPilot\guard", None)],
        task: None,
        ..Windows::default()
    };
    let hidden_task = Windows {
        task: Some(false),
        ..with_vm()
    };
    let task_only = Windows {
        folders: vec![(VM, None), (r"C:\ProgramData\CashPilot\guard", None)],
        task: Some(true),
        ..Windows::default()
    };
    for (name, probe, host) in [
        ("an administrator", alive(seen_by_an_admin), with_vm()),
        ("a normal user", hidden("CashPilot-guard.exe"), with_vm()),
        (
            "the task is hidden",
            hidden("CashPilot-guard.exe"),
            hidden_task,
        ),
        (
            "only the task is seen",
            hidden("CashPilot-guard.exe"),
            task_only,
        ),
        ("nothing can be read", hidden("CashPilot-guard.exe"), unread),
    ] {
        let table = Table::new([(PID, probe)]);
        let mut case = Case::windows(tmp.path(), &table);
        case.host = host;
        assert_eq!(case.stop(), Ok(vec![]), "{name}");
        assert_eq!(table.signals(), [], "{name}");
    }
}

#[test]
fn a_program_that_only_has_the_name_of_the_guard_is_not_trusted() {
    let tmp = tempfile::tempdir().unwrap();
    let mut elsewhere = daemon(tmp.path());
    elsewhere.exe_path = r"C:\Users\u\Downloads\CashPilot-guard.exe".to_owned();
    let mut at_its_place = elsewhere.clone();
    at_its_place.exe_path = GUARD.to_owned();
    for (name, probe, host) in [
        ("another place", alive(elsewhere), with_vm()),
        (
            "no VM here",
            hidden("CashPilot-guard.exe"),
            Windows::default(),
        ),
        (
            "its place, but no VM",
            alive(at_its_place),
            Windows::default(),
        ),
    ] {
        let table = Table::new([(PID, probe)]);
        let mut case = Case::windows(tmp.path(), &table);
        case.host = host;
        let (stop, _) = case.stop().expect_err(name);
        assert!(stop.cause.contains("CashPilot-guard.exe"), "{}", stop.cause);
        assert_eq!(table.signals(), [], "{name}");
    }
}

/// What the user reads about the old VM is only what is known.
#[test]
fn the_notice_and_the_check_say_what_is_known_about_the_old_vm() {
    let guard = r"C:\ProgramData\CashPilot\guard";
    let hidden = || Windows {
        folders: vec![(VM, None), (guard, None)],
        task: Some(false),
        ..Windows::default()
    };
    // The guard counts as seen only when its program and its task were.
    let no_program = || Windows {
        folders: vec![(VM, Some(true)), (guard, Some(true)), (GUARD, None)],
        task: Some(true),
        ..Windows::default()
    };
    let task_unseen = |task| Windows { task, ..with_vm() };
    let no_guard = || Windows {
        folders: vec![(VM, Some(true)), (guard, Some(false))],
        task: Some(false),
        ..Windows::default()
    };
    // An interrupted setup leaves only the folder, and a task of this name can do anything.
    let only_the_folder = || Windows {
        folders: vec![(VM, Some(true)), (guard, Some(true))],
        task: Some(false),
        ..Windows::default()
    };
    let a_folder_as_program = || Windows {
        program_is_a_folder: true,
        ..with_vm()
    };
    let another_task = || Windows {
        task_starts: r"C:\Windows\System32\cmd.exe",
        ..with_vm()
    };
    for (host, part) in [
        (with_vm(), "is still in place"),
        (only_the_folder(), "could not confirm"),
        (a_folder_as_program(), "could not confirm"),
        (another_task(), "could not confirm"),
        (no_program(), "could not confirm"),
        (task_unseen(Some(false)), "could not confirm"),
        (task_unseen(None), "could not confirm"),
        (hidden(), "cannot tell whether"),
        (no_guard(), "cannot find its guard"),
    ] {
        let text = notice(&host).unwrap();
        assert!(text.contains(part), "{text}");
        assert!(
            text.contains("This version cannot manage")
                && text.contains("and nothing was changed."),
            "{text}"
        );
        assert!(
            !text.contains("protected") && !text.contains("not installed"),
            "{text}"
        );
        assert_eq!(
            text.contains("still in place"),
            part.contains("still in place"),
            "{text}"
        );

        let tmp = tempfile::tempdir().unwrap();
        let table = Table::new([]);
        let mut case = Case::windows(tmp.path(), &table);
        case.host = host;
        let report = case.with(run_check);
        assert_eq!(report.exit_code, 2);
        let [found] = &report.findings[..] else {
            panic!("{:?}", report.findings);
        };
        assert_eq!(
            (found.level.as_str(), found.code.as_str(), &found.message),
            ("warn", "old_secure_vm", &text)
        );
    }
    assert_eq!(notice(&Windows::default()), None);
}

#[test]
fn the_folder_and_the_task_say_whether_the_old_guard_is_here() {
    let host = |vm, guard, task| Windows {
        folders: vec![(VM, vm), (r"C:\ProgramData\CashPilot\guard", guard)],
        task,
        ..Windows::default()
    };
    let (yes, no) = (Some(true), Some(false));
    assert_eq!(guard_state(&host(yes, yes, None)), GuardState::Present);
    assert_eq!(guard_state(&host(no, no, None)), GuardState::Absent);
    assert_eq!(guard_state(&host(yes, no, no)), GuardState::Absent);
    assert_eq!(guard_state(&host(yes, no, yes)), GuardState::Present);
    assert_eq!(guard_state(&host(None, None, yes)), GuardState::Present);
    for unknown in [host(None, None, no), host(yes, None, None)] {
        assert!(matches!(guard_state(&unknown), GuardState::Unknown(_)));
    }
}

fn nameless() -> ProcProbe {
    ProcProbe::Unreadable {
        exe_path: None,
        start_time_ms: None,
        reason: "access denied".to_owned(),
    }
}

/// A process this account may not look into. The owner decides where the system names it.
#[test]
fn a_process_of_another_account_does_not_block_and_an_unknown_one_is_not_ours_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    for os in [TargetOs::Windows, TargetOs::MacOs, TargetOs::Linux] {
        for (probe, named) in [(nameless(), false), (hidden("CashPilot Desktop.exe"), true)] {
            let mut table = Table::new([(PID, probe)]);
            let look = |table: &Table| {
                let mut case = Case::new(tmp.path(), table);
                case.os = os;
                case.stop()
            };
            let (stop, _) = look(&table).unwrap_err();
            assert!(stop.next.contains("sign that account out"), "{}", stop.next);
            for order in ["Task Manager", "Activity Monitor", "kill ", "bootout"] {
                assert!(
                    named || !stop.next.contains(order),
                    "{order}: {}",
                    stop.next
                );
            }
            table.of_others.push(PID);
            assert_eq!(look(&table), Ok(vec![]), "{os:?}");
            assert_eq!(table.signals(), []);
        }
    }
}

/// The kernel of Linux gives a process that hides its path a name of 15 bytes, and a program
/// can change it. An old helper is still never overlooked: its registration, its own record
/// and its first argument name it too.
#[test]
fn an_old_helper_with_a_hidden_path_is_recognized_on_linux() {
    const LONG: &str = "/opt/tools/my-own-earning-program";
    let (cut, start) = ("my-own-earning-", Some(1_000));
    for (name, start, registered, recorded, looks_old) in [
        ("CashPilot Desktop", None, None, None, true),
        ("CashPilot Deskt", None, None, None, true),
        ("cashpilot-deskt", None, None, None, true),
        // Renamed, and known by the registration or the record.
        (cut, None, Some(LONG), None, true),
        (cut, None, None, Some(LONG), true),
        // Renamed, and the process has another name than its program.
        ("worker", start, None, Some(LONG), true),
        ("worker", Some(2_900), None, Some(LONG), true),
        ("worker", Some(4_000), None, Some(LONG), false),
        ("worker", start, Some(LONG), None, false),
        (cut, None, None, None, false),
        ("(sd-pam)", start, Some(OLD), None, false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        if let Some(exe) = recorded {
            record(tmp.path(), exe);
        }
        let table = Table::new([(
            PID,
            ProcProbe::Unreadable {
                exe_path: Some(name.to_owned()),
                start_time_ms: start,
                reason: "access denied".to_owned(),
            },
        )]);
        let mut case = Case::new(tmp.path(), &table);
        case.os = TargetOs::Linux;
        case.registration = Registration(registered.map(str::to_owned));
        let context = format!("{name} {start:?} {registered:?} {recorded:?}");
        match case.stop() {
            Err((stop, _)) => {
                assert!(looks_old, "{context}: {}", stop.cause);
                assert!(stop.cause.contains(name), "{context}: {}", stop.cause);
            }
            Ok(stopped) => assert!(!looks_old && stopped.is_empty(), "{context}"),
        }
        assert_eq!(table.signals(), [], "{context}");
    }
}

/// The file was renamed while the helper runs. The record still finds the process, but
/// nothing says that this program is CashPilot, so only the user may end it.
#[test]
fn a_helper_whose_program_was_renamed_is_found_by_its_record() {
    let (tmp, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    record(tmp.path(), OLD);
    for (folder, blocks) in [(tmp.path(), true), (other.path(), false)] {
        let mut id = daemon(folder);
        id.exe_path = "/opt/tools/renamed".to_owned();
        let table = Table::new([(PID, alive(id))]);
        let result = Case::new(tmp.path(), &table).stop();
        assert_eq!(result.is_err(), blocks, "{result:?}");
        assert_eq!(table.signals(), []);
    }
}

/// Its folder cannot be read, so it does not block, but the user reads about it.
#[test]
fn cashpilot_in_another_account_is_told_and_does_not_block() {
    let program = "/Applications/CashPilot Desktop.app/Contents/MacOS/CashPilot Desktop";
    let tmp = tempfile::tempdir().unwrap();
    let mut table = Table::new([]);
    assert_eq!(Case::new(tmp.path(), &table).with(run_check).exit_code, 0);
    table.elsewhere = vec![(812, program.to_owned()), (1, "/sbin/launchd".to_owned())];
    let case = Case::new(tmp.path(), &table);
    assert_eq!(case.find(), Ok(vec![]));
    let report = case.with(run_check);
    assert_eq!(report.exit_code, 2, "{:?}", report.findings);
    let [found] = &report.findings[..] else {
        panic!("{:?}", report.findings);
    };
    assert_eq!(
        (found.level.as_str(), found.code.as_str()),
        ("warn", "other_account")
    );
    let named =
        format!("Another account of this computer runs CashPilotClub: {program} (process 812).");
    assert!(found.message.contains(&named), "{}", found.message);
    assert!(!found.message.contains("launchd"), "{}", found.message);
    assert_eq!(table.signals(), []);
}

/// A window whose folder cannot be read ends when it is closed. The job of the service manager
/// can belong to another folder, so the steps come to it only when the program returns.
#[test]
fn the_steps_end_the_named_program_and_no_other() {
    let tmp = tempfile::tempdir().unwrap();
    for os in [TargetOs::Windows, TargetOs::MacOs, TargetOs::Linux] {
        for role in [ObservedProcessRole::Window, ObservedProcessRole::Daemon] {
            let is_window = role == ObservedProcessRole::Window;
            let mut id = daemon(tmp.path());
            id.role = role;
            id.env_known = false;
            id.env_vars.clear();
            let table = Table::new([(PID, alive(id))]);
            let mut case = Case::new(tmp.path(), &table);
            case.os = os;
            let next = case.find().unwrap_err().next;
            assert!(next.contains("window of the earlier version"), "{next}");
            let job = ["Task Scheduler", "launchctl", "systemctl"]
                .iter()
                .find_map(|name| next.find(name));
            assert_eq!(job.is_none(), is_window, "{next}");
            if let Some(job) = job {
                assert!(next.find("starts again by itself") < Some(job), "{next}");
                assert!(next.find("starts again by itself").is_some(), "{next}");
                assert!(next.find("window") < next.find("end it"), "{next}");
            }
        }
    }
}

/// The steps name what is on the screen of that system. Only macOS had an icon beside it.
#[test]
fn the_steps_do_not_ask_for_an_icon_that_was_not_there() {
    for os in [TargetOs::Windows, TargetOs::MacOs, TargetOs::Linux] {
        for text in [
            texts::quit_the_old_window(os),
            texts::end_the_old_helper(os),
            texts::turn_background_earning_off(os),
        ] {
            let lower = text.to_lowercase();
            assert!(
                !lower.contains("tray") && !lower.contains("menu bar"),
                "{text}"
            );
            assert!(!lower.contains("in settings, turn"), "{text}");
        }
    }
    assert!(texts::try_again().contains("close the CashPilotClub window"));
}
