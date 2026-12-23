//! Which old programs a takeover may stop, and which it must leave alone.

mod support;

use cashpilot_desktop_runtime::handover::Stop;
use cashpilot_desktop_runtime::handover::helpers::{OldHelper, old_helpers, stop_old_helpers};
use cashpilot_desktop_runtime::handover::old_vm::{GuardState, VmHost, guard_state, notice};
use cashpilot_desktop_runtime::handover::replace::{HelperJob, replace_own_helper};
use cashpilot_desktop_runtime::handover::texts;
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_runtime::takeover::{
    CallerRole, Clock, HelperRegistrar, MayEnd, ObservedProcessRole, ProcIdentity, ProcProbe,
    ProcessTable, RewriteResult, StopSignal, TakeoverContext, run_check,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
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
    signals: Mutex<Vec<(u32, StopSignal)>>,
    change: Box<AtLook>,
    signalled: Box<AtSignal>,
    /// The system names another account as the owner of these.
    of_others: Vec<u32>,
    /// What other accounts run.
    elsewhere: Vec<(u32, String)>,
}

impl Table {
    fn new(live: impl IntoIterator<Item = (u32, ProcProbe)>) -> Self {
        Self {
            live: Mutex::new(live.into_iter().collect()),
            looks: Mutex::new(0),
            signals: Mutex::default(),
            change: Box::new(|_, _| {}),
            signalled: Box::new(|pid, _, live| {
                live.remove(&pid);
            }),
            of_others: Vec::new(),
            elsewhere: Vec::new(),
        }
    }
    fn signals(&self) -> Vec<(u32, StopSignal)> {
        self.signals.lock().unwrap().clone()
    }
}

impl ProcessTable for Table {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(self.live.lock().unwrap().keys().copied().collect())
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        let mut looks = self.looks.lock().unwrap();
        *looks += 1;
        let mut live = self.live.lock().unwrap();
        (self.change)(*looks, &mut live);
        live.get(&pid).cloned().unwrap_or(ProcProbe::Gone)
    }
    fn is_of_another_account(&self, pid: u32) -> bool {
        self.of_others.contains(&pid)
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
}

impl<'a> Case<'a> {
    fn new(app: &'a Path, table: &'a Table) -> Self {
        Self {
            os: TargetOs::MacOs,
            app,
            table,
            registration: Registration::default(),
            host: Windows::default(),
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
        let ctx = TakeoverContext::new(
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

/// On Windows the environment of a process is not read, so its folder is not known. The
/// record in the folder does not make up for it.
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
        (ObservedProcessRole::Other, "another CashPilot program"),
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
    let run = app.join(".takeover.run");
    fs::create_dir(&run).unwrap();
    fs::write(
        run.join("3x-processes.json"),
        r#"{"entries":[{"pid":41,"startTimeMs":1000}],"knownExes":[]}"#,
    )
    .unwrap();
    let mut ours = daemon(app);
    ours.exe_path = OWN.to_owned();
    let found = |id: ProcIdentity| Case::new(app, &Table::new([(PID, alive(id))])).find();
    assert_eq!(found(ours.clone()), Ok(vec![]));
    // An old version at our path: the path alone proves nothing.
    ours.start_time_ms = 1_001;
    assert_eq!(found(ours.clone()).unwrap().len(), 1);
    // Started from our file after us: it has not recorded itself yet.
    ours.start_time_ms = 5_000;
    assert_eq!(found(ours).unwrap(), []);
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
        case(&mut case_);
        case_.find().unwrap().len()
    };
    let none = |_: &mut Case<'_>| {};
    for exe in [
        OLD,
        "/usr/bin/cashpilot-desktop",
        "/home/u/CashPilot-Desktop-linux-amd64",
    ] {
        assert_eq!(found(exe, &none), 1, "{exe}");
    }
    for exe in [
        "/usr/bin/cashpilot-worker",
        "/usr/bin/bash",
        "/tmp/CashPilot-Desktop-windows-amd64-setup.exe",
    ] {
        assert_eq!(found(exe, &none), 0, "{exe}");
    }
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
    };
    let hidden_task = Windows {
        task: Some(false),
        ..with_vm()
    };
    let task_only = Windows {
        folders: vec![(VM, None), (r"C:\ProgramData\CashPilot\guard", None)],
        task: Some(true),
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
    };
    // The guard counts as seen only when its program and its task were.
    let no_program = || Windows {
        folders: vec![(VM, Some(true)), (guard, Some(true)), (GUARD, None)],
        task: Some(true),
    };
    let task_unseen = |task| Windows { task, ..with_vm() };
    let no_guard = || Windows {
        folders: vec![(VM, Some(true)), (guard, Some(false))],
        task: Some(false),
    };
    for (host, part) in [
        (with_vm(), "the old guard is still in place"),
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

/// The file was renamed while the helper runs: the record still names the process, and its
/// folder is proven as always.
#[test]
fn a_helper_whose_program_was_renamed_is_found_by_its_record() {
    let (tmp, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    record(tmp.path(), OLD);
    for (folder, stopped) in [(tmp.path(), vec![PID]), (other.path(), vec![])] {
        let mut id = daemon(folder);
        id.exe_path = "/opt/tools/renamed".to_owned();
        let table = Table::new([(PID, alive(id))]);
        assert_eq!(Case::new(tmp.path(), &table).stop(), Ok(stopped));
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
        format!("Another account of this computer runs CashPilot: {program} (process 812).");
    assert!(found.message.contains(&named), "{}", found.message);
    assert!(!found.message.contains("launchd"), "{}", found.message);
    assert_eq!(table.signals(), []);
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
    assert!(texts::TRY_AGAIN.contains("close the CashPilot window"));
}

/// A service manager that notes what it is asked for.
#[derive(Default)]
struct Service {
    events: Mutex<Vec<&'static str>>,
    fails: Option<&'static str>,
    disabled: bool,
    /// The process that runs for the loaded job, if there is one.
    job: Option<u32>,
}

impl Service {
    fn step(&self, name: &'static str) -> Result<(), String> {
        self.events.lock().unwrap().push(name);
        match self.fails == Some(name) {
            true => Err(format!("{name} failed")),
            false => Ok(()),
        }
    }
}

impl HelperRegistrar for Service {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(Some(OWN.to_owned()))
    }
    fn rewrite_in_place(&self, _: &str, _: &[String], _: bool) -> Result<RewriteResult, String> {
        self.step("register").map(|()| RewriteResult::Rewritten)
    }
}

impl HelperJob for Service {
    fn enabled(&self) -> Result<bool, String> {
        Ok(!self.disabled)
    }
    fn unload(&self, may_end: MayEnd<'_>) -> Result<(), String> {
        if let Some(pid) = self.job {
            may_end(pid)?;
        }
        self.step("unload")
    }
    fn start(&self) -> Result<(), String> {
        self.step("start")
    }
}

fn replace(app: &Path, table: &Table, service: &Service) -> Result<bool, String> {
    Case::new(app, table).with(|ctx| replace_own_helper(ctx, service, service, &[]))
}

fn our_daemon(app: &Path) -> ProcIdentity {
    ProcIdentity {
        exe_path: OWN.to_owned(),
        ..daemon(app)
    }
}

/// An update proves and stops the helper the way a takeover does, and after a failed step
/// nothing is started.
#[test]
fn a_replacement_proves_registers_stops_and_then_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path();
    let table = Table::new([(PID, alive(our_daemon(app)))]);
    let service = Service {
        job: Some(PID),
        ..Service::default()
    };
    assert_eq!(replace(app, &table, &service), Ok(true));
    assert_eq!(
        *service.events.lock().unwrap(),
        ["register", "unload", "start"]
    );
    assert_eq!(table.signals(), [(PID, StopSignal::Term)]);

    for (fails, events, stops) in [
        ("register", &["register"][..], false),
        ("unload", &["register", "unload"], false),
        ("start", &["register", "unload", "start"], true),
    ] {
        let table = Table::new([(PID, alive(our_daemon(app)))]);
        let service = Service {
            fails: Some(fails),
            ..Service::default()
        };
        let why = replace(app, &table, &service).expect_err(fails);
        assert!(why.contains(&format!("{fails} failed")), "{why}");
        assert_eq!(why.contains("background earning is off"), stops, "{why}");
        assert_eq!(*service.events.lock().unwrap(), events, "{fails}");
        assert_eq!(!table.signals().is_empty(), stops, "{fails}");
    }

    // It ignores the stop: no second one beside it.
    let mut table = Table::new([(PID, alive(our_daemon(app)))]);
    table.signalled = Box::new(|_, _, _| {});
    let service = Service::default();
    assert!(replace(app, &table, &service).is_err());
    assert_eq!(*service.events.lock().unwrap(), ["register", "unload"]);
}

#[test]
fn a_replacement_stops_nothing_that_is_not_proven() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path();
    // Its folder cannot be read.
    let mut unread = our_daemon(app);
    unread.env_known = false;
    let table = Table::new([(PID, alive(unread))]);
    let service = Service::default();
    assert!(replace(app, &table, &service).is_err());
    assert_eq!(table.signals(), []);
    assert_eq!(*service.events.lock().unwrap(), [""; 0]);

    // The service manager has started another process since the look.
    let table = Table::new([(PID, alive(our_daemon(app)))]);
    let service = Service {
        job: Some(PID + 1),
        ..Service::default()
    };
    assert!(replace(app, &table, &service).is_err());
    assert_eq!(table.signals(), []);
    assert_eq!(*service.events.lock().unwrap(), ["register"]);

    // Another folder's helper, and another window of this folder, stay.
    let other = tempfile::tempdir().unwrap();
    let mut window = our_daemon(app);
    window.role = ObservedProcessRole::Window;
    let table = Table::new([(40, alive(our_daemon(other.path()))), (PID, alive(window))]);
    assert_eq!(replace(app, &table, &Service::default()), Ok(true));
    assert_eq!(table.signals(), []);
}

#[test]
fn a_helper_the_user_turned_off_is_not_started_by_an_update() {
    let tmp = tempfile::tempdir().unwrap();
    let table = Table::new([(PID, alive(our_daemon(tmp.path())))]);
    let service = Service {
        disabled: true,
        ..Service::default()
    };
    assert_eq!(replace(tmp.path(), &table, &service), Ok(false));
    assert_eq!(*service.events.lock().unwrap(), [""; 0]);
    assert_eq!(table.signals(), []);
}
