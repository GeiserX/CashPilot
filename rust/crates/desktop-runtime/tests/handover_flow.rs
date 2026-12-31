//! The whole takeover, from the first look to `Done`, on a computer whose service manager
//! starts the registered helper again as soon as it ends.

#[path = "support/no_vm.rs"]
mod no_vm;
use no_vm::NoVm;

mod support;

#[path = "handover/native.rs"]
mod native;

use cashpilot_backup::verify_backup_readonly;
use cashpilot_desktop_runtime::fault::set_hook;
use cashpilot_desktop_runtime::handover::flow::{earning_note, news, news_are_read};
use cashpilot_desktop_runtime::handover::guard;
use cashpilot_desktop_runtime::handover::old_vm::VmHost;
use cashpilot_desktop_runtime::handover::start::{DataState, data_state, ready_to_open};
use cashpilot_desktop_runtime::handover::texts::{self, earning_uses_another_copy};
use cashpilot_desktop_runtime::helper::{RegistrationBinding, RegistrationLock};
use cashpilot_desktop_runtime::paths::TargetOs;
use cashpilot_desktop_runtime::takeover::{
    CallerRole, CheckReport, Clock, HelperRegistrar, IsOurs, LoadedJob, ObservedProcessRole,
    ProcIdentity, ProcProbe, ProcessTable, RegistrationStatus, RewriteResult, StopSignal,
    TakeoverContext, TakeoverOutcome, TakeoverState, enter_folder, is_done_since, judge_loaded_job,
    read_takeover_record, run, run_check, run_daemon_with_backoff,
};
use cashpilot_desktop_runtime::task_read;
use cashpilot_desktop_runtime::uninstall::StartMark;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use support::*;

const OLD: &str = "/Applications/CashPilot Desktop.app/Contents/MacOS/CashPilot Desktop";
const OWN: &str = "/Applications/New/cashpilot-desktop";
const HELPER: u32 = 41;
/// The tests that try every point share the work.
const THREADS: usize = 6;

type Env = BTreeMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Job {
    exe: String,
    args: Vec<String>,
    /// The folder a job without `--data-dir` serves. `None`: the folder of the test.
    folder: Option<PathBuf>,
}

/// What the computer holds beside the data folder. A clone is what a kill leaves.
#[derive(Clone, Default)]
struct Computer {
    registration: Option<Job>,
    registration_unreadable: bool,
    /// The setup can be read, but not the environment that says which folder it serves.
    environment_unreadable: bool,
    /// This file beside the setup cannot be read.
    drop_in: Option<PathBuf>,
    /// A job the service manager still runs although nothing on disk names it.
    loaded: Option<Job>,
    processes: BTreeMap<u32, ProcIdentity>,
    next_pid: u32,
    /// The old helper ignores every signal.
    stubborn: bool,
    /// This process ends as soon as it was looked at.
    ends_after_a_look: Option<u32>,
    /// Of this process only the program can be read.
    unreadable: Option<u32>,
    /// The system does not say who owns a process.
    owners_unknown: bool,
    /// Which start of each process this is. Only Linux says it.
    marks: BTreeMap<u32, i64>,
    /// So many times the clock is set right before a signal. The start times move with it.
    clock_changes: u32,
    /// Right before a signal this process has the number of the one that is meant.
    takes_the_number: Option<ProcIdentity>,
    /// The environment of the processes cannot be read.
    folders_hidden: bool,
    fence_fails: bool,
    fence_does_nothing: bool,
    install_fails: bool,
    /// The registration has something that no version writes.
    odd_setting: bool,
    /// A new registration has no place.
    no_place: bool,
    /// The system of this computer. `None`: macOS.
    os: Option<TargetOs>,
    /// This program runs from here, not from [`OWN`].
    runs_from: Option<&'static str>,
    on_a_disk_image: bool,
    /// launchd does not answer.
    launchd_silent: bool,
    /// It cannot be told which folder the loaded job serves.
    job_folder_unclear: bool,
    /// How often launchd was asked about the loaded job.
    job_questions: usize,
    /// The unload fails after its note, and the job stays.
    unload_fails: bool,
    free: Option<u64>,
    /// The last attempt of the daemon made a copy.
    published_last_time: bool,
    key: Option<String>,
    /// Right before the fence the service manager has started the helper again.
    restarts_at_fence: bool,
    /// The record that the holder of the takeover lock writes while this start waits.
    holder_record: Option<String>,
    /// The app is started with `--data-dir`.
    names_its_folder: bool,
    /// How often the setup was read.
    reads: usize,
    /// Somebody puts this setup there just before the lock for it is taken.
    changed_before_the_lock: Option<Job>,
    /// The setup cannot be read any more from just before the lock for it is taken.
    unreadable_before_the_lock: bool,
    /// A Secure VM is installed.
    secure_vm: bool,
    /// What happened, in order.
    events: Vec<String>,
}

struct HasVm;

impl VmHost for HasVm {
    fn folder_exists(&self, _: &str) -> Result<bool, String> {
        Ok(true)
    }
    fn task_exists(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn is_file(&self, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn task_program(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
}

struct World {
    app: PathBuf,
    is: Mutex<Computer>,
    env: OnceLock<Env>,
    /// The home folder of the account, when a test needs one.
    home: OnceLock<tempfile::TempDir>,
    time: Mutex<u64>,
    /// Another program holds this until the given number of waits is over.
    migrate_holder: Mutex<Option<(u32, cashpilot_backup::MigrateLock)>>,
}

impl World {
    fn new(app: &Path, is: Computer) -> Arc<Self> {
        Arc::new(Self {
            app: app.to_owned(),
            is: Mutex::new(is),
            env: OnceLock::new(),
            home: OnceLock::new(),
            time: Mutex::new(1_000),
            migrate_holder: Mutex::default(),
        })
    }

    /// The old version with its helper running, on `app`.
    fn old(app: &Path) -> Arc<Self> {
        Self::new(app, old_computer())
    }

    fn set<T>(&self, change: impl FnOnce(&mut Computer) -> T) -> T {
        change(&mut self.is.lock().unwrap())
    }

    fn get<T>(&self, look: impl FnOnce(&Computer) -> T) -> T {
        look(&self.is.lock().unwrap())
    }

    fn with<T>(&self, role: CallerRole, act: impl FnOnce(&TakeoverContext<'_>) -> T) -> T {
        let keychain = TestKeychain {
            key: self.get(|is| is.key.clone()),
            ..TestKeychain::default()
        };
        let no_env = Env::new();
        let mut ctx = TakeoverContext::new(
            role,
            self.get(|is| is.os).unwrap_or(TargetOs::MacOs),
            &self.app,
            self.get(|is| is.names_its_folder).then_some(&*self.app),
            self.env.get().unwrap_or(&no_env),
            10,
            Some(11),
            self.get(|is| is.runs_from).unwrap_or(OWN),
            5_000,
            self,
            self,
            &keychain,
            self,
        )
        .with_vm_host(self.vm())
        .with_legacy_hostname("old-host");
        ctx.free_disk_bytes_override = Some(Ok(self.get(|is| is.free).unwrap_or(u64::MAX)));
        ctx.published_last_time = self.get(|is| is.published_last_time);
        let result = act(&ctx);
        assert!(
            keychain.writes.lock().unwrap().is_empty(),
            "the takeover wrote into the keychain"
        );
        result
    }

    fn start(&self) -> TakeoverOutcome {
        self.with(CallerRole::Window, |ctx| run(ctx).unwrap())
    }

    fn check(&self) -> CheckReport {
        self.with(CallerRole::Window, run_check)
    }

    fn vm(&self) -> &'static dyn VmHost {
        match self.get(|is| is.secure_vm) {
            true => &HasVm,
            false => &NoVm,
        }
    }

    /// Why a setup may not replace the earlier program.
    fn setup_refusal(&self) -> Option<&'static str> {
        let answer = guard::check_upgrade(
            &self.app,
            self.env.get().unwrap_or(&Env::new()),
            self,
            self.vm(),
        );
        answer.err().map(|stop| stop.reason)
    }

    /// The program and the arguments of the setup, read as the scheduled task on Windows is.
    fn setup(&self) -> Result<Option<(String, Vec<String>)>, String> {
        let text = task_read::read(|| {
            self.set(|is| {
                is.reads += 1;
                if is.registration_unreadable {
                    return Err("access denied".to_owned());
                }
                let job = is.registration.as_ref();
                Ok(job.map(|job| serde_json::to_string(&(&job.exe, &job.args)).unwrap()))
            })
        })?;
        Ok(text.map(|text| serde_json::from_str(&text).unwrap()))
    }

    fn events(&self) -> Vec<String> {
        self.get(|is| is.events.clone())
    }

    /// The process the service manager runs for the job now. Taking the job away ends it.
    fn job_process(&self) -> Option<u32> {
        self.set(|is| {
            if is.restarts_at_fence {
                is.processes.retain(|_, id| id.exe_path != OLD);
                supervise(is);
            }
            is.processes
                .iter()
                .find(|(_, id)| id.exe_path == OLD)
                .map(|(pid, _)| *pid)
        })
    }

    fn old_runs(&self) -> bool {
        self.get(|is| is.processes.values().any(|id| id.exe_path == OLD))
    }

    fn done(&self) -> TakeoverOutcome {
        let out = self.start();
        assert_eq!(
            out.state,
            TakeoverState::Done,
            "{}: {}",
            out.reason,
            out.detail
        );
        out
    }

    fn refused(&self) -> TakeoverOutcome {
        let out = self.start();
        assert_eq!(out.state, TakeoverState::Refused);
        reads_well(&out.detail);
        out
    }
}

fn old_computer() -> Computer {
    let mut is = Computer {
        registration: Some(Job {
            exe: OLD.to_owned(),
            args: vec!["--daemon".to_owned()],
            folder: None,
        }),
        next_pid: HELPER,
        ..Computer::default()
    };
    supervise(&mut is);
    is
}

/// The service manager: the registered helper always runs.
fn supervise(is: &mut Computer) {
    let Some(job) = is.registration.clone().or_else(|| is.loaded.clone()) else {
        return;
    };
    if job.exe != OLD || is.processes.values().any(|id| id.exe_path == OLD) {
        return;
    }
    is.events.push("start old".to_owned());
    let pid = is.next_pid;
    is.next_pid += 1;
    is.processes.insert(pid, helper_process(job.folder));
}

fn helper_process(folder: Option<PathBuf>) -> ProcIdentity {
    ProcIdentity {
        exe_path: OLD.to_owned(),
        start_time_ms: 1_000,
        role: ObservedProcessRole::Daemon,
        argv_known: true,
        data_dir: None,
        settings_dir_named: false,
        env_known: true,
        env_vars: folder
            .map(|dir| env_of(&dir))
            .unwrap_or_else(|| Env::from([("HERE".to_owned(), String::new())])),
    }
}

/// An old helper notes its program at its start. Without a registration that proves it.
fn noted_by_the_old_helper(app: &Path) {
    let record = format!(r#"{{"version":"2.3.0","exe":{OLD:?},"pid":{HELPER},"started":1000}}"#);
    fs::write(app.join("helper-version"), record).unwrap();
}

/// The user opens the old version.
fn open_old_window(is: &mut Computer) {
    let window = ProcIdentity {
        role: ObservedProcessRole::Window,
        ..helper_process(None)
    };
    is.processes.insert(77, window);
}

fn env_of(folder: &Path) -> Env {
    Env::from([(
        "CASHPILOT_DESKTOP_DATA_DIR".to_owned(),
        folder.display().to_string(),
    )])
}

impl ProcessTable for World {
    fn list_pids(&self) -> Result<Vec<u32>, String> {
        Ok(self.get(|is| is.processes.keys().copied().collect()))
    }
    fn probe(&self, pid: u32) -> ProcProbe {
        let Some(mut id) = self.get(|is| is.processes.get(&pid).cloned()) else {
            return ProcProbe::Gone;
        };
        if self.get(|is| is.unreadable == Some(pid)) {
            return ProcProbe::Unreadable {
                exe_path: Some(id.exe_path),
                start_time_ms: None,
                reason: "denied".to_owned(),
            };
        }
        if id.env_vars.contains_key("HERE") {
            id.env_vars = env_of(&self.app);
        }
        if self.get(|is| is.folders_hidden) {
            id.env_known = false;
            id.env_vars.clear();
        }
        self.set(|is| {
            if is.ends_after_a_look == Some(pid) {
                is.processes.remove(&pid);
            }
        });
        ProcProbe::Alive(id)
    }
    fn is_of_this_account(&self, _: u32) -> bool {
        self.get(|is| !is.owners_unknown)
    }
    fn start_mark(&self, pid: u32) -> Option<StartMark> {
        self.get(|is| is.marks.get(&pid).copied())
            .map(|start_ticks| StartMark {
                boot_id: "boot".to_owned(),
                start_ticks,
            })
    }
    /// As the real one: a process with another start time gets no signal, and that is no error.
    fn signal_verified(
        &self,
        pid: u32,
        expected: &ProcIdentity,
        sig: StopSignal,
    ) -> Result<(), String> {
        let is_meant = self.set(|is| {
            if is.clock_changes > 0 {
                is.clock_changes -= 1;
                for id in is.processes.values_mut() {
                    id.start_time_ms += 3_600_000;
                }
            }
            if let Some(other) = is.takes_the_number.take() {
                is.processes.insert(pid, other);
                is.marks.insert(pid, 2);
            }
            let now = is.processes.get(&pid);
            now.is_none_or(|now| now.start_time_ms == expected.start_time_ms)
        });
        match is_meant {
            true => self.signal(pid, sig),
            false => Ok(()),
        }
    }
    fn signal(&self, pid: u32, sig: StopSignal) -> Result<(), String> {
        self.set(|is| {
            is.events.push(format!("{sig:?} {pid}"));
            if !is.stubborn {
                is.processes.remove(&pid);
            }
            supervise(is);
        });
        Ok(())
    }
}

impl HelperRegistrar for World {
    fn registered_exe(&self) -> Result<Option<String>, String> {
        Ok(self.setup()?.map(|(exe, _)| exe))
    }
    fn registered_args_match(&self, args: &[String]) -> Result<bool, String> {
        Ok(self.setup()?.is_some_and(|(_, own)| own == args))
    }
    fn registered_args(&self) -> Result<Option<Vec<String>>, String> {
        Ok(self.setup()?.map(|(_, args)| args))
    }
    fn try_lock_registration(&self) -> Result<Option<RegistrationLock>, String> {
        self.set(|is| {
            if let Some(job) = is.changed_before_the_lock.take() {
                is.registration = Some(job);
            }
            is.registration_unreadable |= is.unreadable_before_the_lock;
        });
        Ok(Some(RegistrationLock::unmodelled()))
    }
    fn unknown_setting(&self) -> Result<Option<String>, String> {
        self.setup()?;
        Ok(self.get(|is| is.odd_setting).then(|| "Nice=5".to_owned()))
    }
    fn registration_changed_by(&self) -> Option<PathBuf> {
        self.get(|is| is.drop_in.clone())
    }
    fn is_on_a_disk_image(&self, _: &str) -> bool {
        self.get(|is| is.on_a_disk_image)
    }
    fn loaded_job(&self, own: &str, is_ours: IsOurs<'_>) -> Result<Option<LoadedJob>, String> {
        let print = self.set(|is| {
            is.job_questions += 1;
            if is.launchd_silent {
                return Err("launchctl print gave no answer in time".to_owned());
            }
            Ok(printed(is.loaded.as_ref()))
        });
        judge_loaded_job(print, own, is_ours, &|_| {
            self.set(|is| {
                is.job_questions += 1;
                match is.loaded.as_ref().and_then(|job| job.folder.as_ref()) {
                    _ if is.job_folder_unclear => {
                        RegistrationBinding::Unknown("launchctl getenv failed".to_owned())
                    }
                    Some(dir) => RegistrationBinding::AnotherFolder(dir.display().to_string()),
                    None => RegistrationBinding::ThisFolder,
                }
            })
        })
    }
    fn check_loaded_job_leaves_this_folder(&self, exe: &str) -> Result<(), String> {
        let is_this_folders = |job: &Job| job.exe != exe && job.folder.is_none();
        if self.get(|is| is.loaded.as_ref().is_some_and(is_this_folders)) {
            return Err("launchd still has the old helper job loaded".to_owned());
        }
        Ok(())
    }
    fn prepare_rewrite(&self, _: &str, _: &[String]) -> Result<(), String> {
        if self.get(|is| is.no_place) {
            return Err("cannot write in LaunchAgents: no space left on device".to_owned());
        }
        Ok(())
    }
    fn registered_helper_env(&self) -> Result<Option<Env>, String> {
        if let Some(file) = self.get(|is| is.drop_in.clone()) {
            return Err(format!("cannot read systemd drop-in {}", file.display()));
        }
        if self.get(|is| is.environment_unreadable) {
            return Err("launchctl getenv gave no answer in time".to_owned());
        }
        let folder = self.get(|is| is.registration.as_ref().and_then(|job| job.folder.clone()));
        Ok(Some(env_of(&folder.unwrap_or_else(|| self.app.clone()))))
    }
    fn registration_content(&self) -> Result<Option<String>, String> {
        Ok(self.get(|is| is.registration.as_ref().map(|job| format!("{job:?}"))))
    }
    fn fence_launch_authority(
        &self,
        exe: &str,
        args: &[String],
        may_end: cashpilot_desktop_runtime::takeover::MayEnd<'_>,
    ) -> Result<RewriteResult, String> {
        if let Some(pid) = self.job_process() {
            may_end(pid)?;
        }
        self.set(|is| {
            is.events.push("fence".to_owned());
            if is.fence_fails {
                return Err("launchctl said no".to_owned());
            }
            another_folders_job_stays(is)?;
            if is.fence_does_nothing {
                return Ok(RewriteResult::Unchanged);
            }
            is.loaded = None;
            Ok(register(is, exe, args))
        })
    }
    fn fence_unregistered_launch_authority(
        &self,
        _: &str,
        may_end: cashpilot_desktop_runtime::takeover::MayEnd<'_>,
        note: &dyn Fn(bool) -> Result<(), String>,
    ) -> Result<bool, String> {
        if self.get(|is| is.loaded.is_none()) {
            return Ok(false);
        }
        self.get(another_folders_job_stays)?;
        if let Some(pid) = self.job_process() {
            may_end(pid)?;
        }
        note(true)?;
        if self.get(|is| is.unload_fails) {
            note(false)?;
            return Err("the helper job is still loaded".to_owned());
        }
        self.set(|is| {
            is.events.push("unload".to_owned());
            is.loaded = None;
        });
        Ok(true)
    }
    fn rewrite_in_place(
        &self,
        exe: &str,
        args: &[String],
        _: bool,
    ) -> Result<RewriteResult, String> {
        self.setup()?;
        self.set(|is| {
            is.events.push("install".to_owned());
            if is.install_fails {
                return Err("launchctl said no".to_owned());
            }
            Ok(register(is, exe, args))
        })
    }
}

/// As the real fence: only a job of this folder may be unloaded.
fn another_folders_job_stays(is: &Computer) -> Result<(), String> {
    match is.loaded.as_ref().and_then(|job| job.folder.as_ref()) {
        Some(dir) => Err(format!("launchd has the job of {} loaded", dir.display())),
        None => Ok(()),
    }
}

/// What `launchctl print` says about the job.
fn printed(job: Option<&Job>) -> (bool, String, String) {
    match job {
        Some(job) => (
            true,
            format!("gui/501/helper = {{\n\tprogram = {}\n}}\n", job.exe),
            String::new(),
        ),
        None => (false, String::new(), "Could not find service".to_owned()),
    }
}

fn register(is: &mut Computer, exe: &str, args: &[String]) -> RewriteResult {
    let folder = is.registration.as_ref().and_then(|job| job.folder.clone());
    let job = Some(Job {
        exe: exe.to_owned(),
        args: args.to_vec(),
        folder,
    });
    if is.registration == job && !is.odd_setting {
        return RewriteResult::Unchanged;
    }
    is.registration = job;
    // It has only what this version writes.
    is.odd_setting = false;
    RewriteResult::Rewritten
}

impl Clock for World {
    fn now_rfc3339(&self) -> String {
        "2026-12-23T10:11:12Z".to_owned()
    }
    fn now_ms(&self) -> u64 {
        *self.time.lock().unwrap()
    }
    fn sleep(&self, dur: Duration) {
        *self.time.lock().unwrap() += u64::try_from(dur.as_millis()).unwrap();
        let mut holder = self.migrate_holder.lock().unwrap();
        match holder.as_mut() {
            Some((0, _)) => *holder = None,
            Some((waits, _)) => *waits -= 1,
            None => {}
        }
        if let Some(record) = self.set(|is| is.holder_record.take()) {
            fs::write(self.app.join("data/takeover.json"), record).unwrap();
        }
    }
}

/// Every line the user reads is whole sentences. The technical cause is one line of its own.
fn reads_well(text: &str) {
    for line in text.lines().filter(|line| !line.starts_with("Why: ")) {
        let said = line.strip_prefix("What to do: ").unwrap_or(line);
        assert!(said.starts_with(|c: char| c.is_ascii_uppercase()), "{line}");
        assert!(line.ends_with('.') && !line.ends_with(".."), "{line}");
    }
    assert!(text.contains("\nWhat to do: "), "{text}");
}

/// The user's data, without what a takeover keeps for itself.
fn data(app: &Path) -> BTreeMap<String, Vec<u8>> {
    picture(app, &|rel| {
        [
            "backups",
            ".takeover.run",
            ".takeover.lock",
            ".migrate.lock",
            "config.json.lock",
            ".client_id.lock",
            "data/takeover.json",
        ]
        .contains(&rel)
    })
}

/// The finished copies, with every byte.
fn copies(app: &Path) -> BTreeMap<String, Vec<u8>> {
    if !app.join("backups").exists() {
        return BTreeMap::new();
    }
    picture(&app.join("backups"), &|_| false)
}

fn copy_folders(app: &Path) -> Vec<PathBuf> {
    fs::read_dir(app.join("backups")).map_or(Vec::new(), |dir| {
        dir.map(|entry| entry.unwrap().path()).collect()
    })
}

/// Run `act` while `hook` sees every named point.
fn hooked<T>(
    hook: impl FnMut(&str) -> std::io::Result<()> + 'static,
    act: impl FnOnce() -> T,
) -> T {
    set_hook(Some(Box::new(hook)));
    let result = act();
    set_hook(None);
    result
}

fn assert_taken_over(world: &World, context: &str) {
    let app = &world.app;
    assert_eq!(
        data_state(app, &Env::new(), None),
        Ok(DataState::Current),
        "{context}"
    );
    assert_eq!(earnings(&app.join(DATABASE)), ["first"], "{context}");
    assert!(!world.old_runs(), "{context}: the old helper runs");
    assert_eq!(
        world.get(|is| is.registration.as_ref().map(|job| job.exe.clone())),
        Some(OWN.to_owned()),
        "{context}"
    );
    assert!(is_done_since(app, 0), "{context}");
    assert!(
        !app.join(".takeover.run/fenced-from.json").exists(),
        "{context}"
    );
    // The next start has nothing left to do.
    let before = (data(app), copies(app), world.events().len());
    let out = world.done();
    assert!(!out.migrated, "{context}");
    assert_eq!(before.0, data(app), "{context}");
    assert_eq!(before.1, copies(app), "{context}");
    assert!(
        world.events()[before.2..].iter().all(|e| e == "install"),
        "{context}: {:?}",
        world.events()
    );
}

#[test]
fn a_takeover_fences_stops_copies_updates_and_then_installs() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let points = Rc::new(RefCell::new(Vec::new()));
    let (seen, at) = (points.clone(), world.clone());
    let out = hooked(
        move |point| {
            if ["publish handover-", "committed "]
                .iter()
                .any(|p| point.starts_with(p))
            {
                at.set(|is| is.events.push(point.split(' ').next().unwrap().to_owned()));
                assert!(!at.old_runs(), "{point} while the old helper runs");
            }
            seen.borrow_mut().push(point.to_owned());
            Ok(())
        },
        || world.done(),
    );
    assert!(out.migrated);
    assert_eq!(out.stopped_pids, [HELPER]);
    assert_eq!(out.registration, RegistrationStatus::Rewritten);
    assert_eq!(
        world.events(),
        [
            "start old",
            "fence",
            "Term 41",
            "publish",
            "committed",
            "install"
        ]
    );
    // The copy is whole and holds the folder from before.
    let [copy] = &copy_folders(tmp.path())[..] else {
        panic!("not one copy");
    };
    whole(copy);
    assert_eq!(
        fs::read(copy.join("config.json")).unwrap(),
        br#"{"timezone":"Europe/Madrid"}"#
    );
    assert_taken_over(&world, "");
}

/// Every point where a takeover writes, as the place of a kill: what the folder, the
/// registration and the processes are at that moment is what the next start finds.
#[test]
fn a_kill_at_any_point_ends_in_done_at_the_next_start() {
    let tmp = old_folder();
    let kills = tempfile::tempdir().unwrap();
    let world = World::old(tmp.path());
    let found: Rc<RefCell<Vec<Kill>>> = Rc::default();
    let (seen, at, into) = (found.clone(), world.clone(), kills.path().to_owned());
    hooked(
        move |point| {
            let mut seen = seen.borrow_mut();
            let folder = into.join(seen.len().to_string());
            copy_tree(&at.app, &folder);
            seen.push((point.to_owned(), folder, at.is.lock().unwrap().clone()));
            Ok(())
        },
        || world.done(),
    );
    let found = found.take();
    for wanted in [
        "fenced",
        "stopped",
        "publish",
        "commit",
        "committed",
        "installed",
    ] {
        assert!(
            found
                .iter()
                .any(|(point, ..)| point.split(' ').next() == Some(wanted)),
            "no kill at {wanted}"
        );
    }
    let found = Mutex::new(found);
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                while let Some((point, folder, computer)) = take(&found) {
                    start_after_a_kill(&point, &folder, computer);
                }
            });
        }
    });
}

type Kill = (String, PathBuf, Computer);

fn take(found: &Mutex<Vec<Kill>>) -> Option<Kill> {
    found.lock().unwrap().pop()
}

fn start_after_a_kill(point: &str, folder: &Path, computer: Computer) {
    let published: Vec<_> = copy_folders(folder)
        .into_iter()
        .filter(|dir| dir.join("manifest.json").exists())
        .map(|dir| (picture(&dir, &|_| false), dir))
        .collect();
    let next = World::new(folder, computer);
    next.done();
    for (before, dir) in published {
        assert_eq!(before, picture(&dir, &|_| false), "{point}: a copy changed");
    }
    assert_taken_over(&next, point);
    fs::remove_dir_all(folder).unwrap();
}

/// The computer as a kill at the first point that starts with `at` leaves it.
fn killed_at(world: &Arc<World>, at: &'static str, folder: &Path) -> Arc<World> {
    let left: Rc<RefCell<Option<Computer>>> = Rc::default();
    let (note, now, into) = (left.clone(), world.clone(), folder.to_owned());
    hooked(
        move |point| {
            let mut note = note.borrow_mut();
            if note.is_none() && point.starts_with(at) {
                copy_tree(&now.app, &into);
                *note = Some(now.is.lock().unwrap().clone());
            }
            Ok(())
        },
        || world.done(),
    );
    World::new(folder, left.take().expect(at))
}

/// The registration was the only thing that named the old program, and the fence has already
/// replaced it. The next start still knows which program it has to stop.
#[test]
fn a_kill_after_the_fence_does_not_forget_the_old_program() {
    let odd = "/opt/tools/earner";
    let (tmp, kills) = (old_folder(), tempfile::tempdir().unwrap());
    let world = World::old(tmp.path());
    world.set(|is| {
        is.registration.as_mut().unwrap().exe = odd.to_owned();
        is.processes.get_mut(&HELPER).unwrap().exe_path = odd.to_owned();
    });
    let next = killed_at(&world, "fenced", &kills.path().join("app"));
    assert_eq!(
        next.get(|is| is.registration.clone().unwrap().exe),
        OWN,
        "the fence is written"
    );
    assert!(next.get(|is| is.processes.contains_key(&HELPER)));
    assert_eq!(next.done().stopped_pids, [HELPER]);
    assert_taken_over(&next, "an odd program");
}

/// An earlier start was cut off after it had changed the data. Whatever stops this one, it
/// never says that nothing has changed.
#[test]
fn a_failure_after_a_cut_off_update_does_not_say_that_nothing_changed() {
    type Break = fn(&World);
    let causes: [(&str, Break); 3] = [
        ("before the fence", |w| w.set(|is| is.free = Some(1_000))),
        ("at the fence", |w| w.set(|is| is.fence_fails = true)),
        ("after the stop", |_| {}),
    ];
    for (place, cause) in causes {
        let (tmp, kills) = (old_folder(), tempfile::tempdir().unwrap());
        let next = killed_at(
            &World::old(tmp.path()),
            "committed",
            &kills.path().join("app"),
        );
        cause(&next);
        let out = hooked(
            move |point| {
                if place == "after the stop" && point.starts_with("stopped ") {
                    return Err(Error::new(ErrorKind::StorageFull, "disk full"));
                }
                Ok(())
            },
            || next.refused(),
        );
        assert!(
            out.detail
                .starts_with("CashPilotClub did not finish the update of your data."),
            "{place}: {}",
            out.detail
        );
        next.set(|is| {
            is.free = None;
            is.fence_fails = false;
        });
        next.done();
        assert_taken_over(&next, place);
    }
}

/// Every write that fails, as on a full or broken disk: the text tells what is true, and
/// the next start finishes.
#[test]
fn a_failure_at_any_point_is_told_as_it_is_and_the_next_start_finishes() {
    let next = AtomicUsize::new(0);
    let points = AtomicUsize::new(0);
    let told = Mutex::new(BTreeSet::new());
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                while let Some(text) = fail_at(next.fetch_add(1, Ordering::SeqCst)) {
                    points.fetch_add(1, Ordering::SeqCst);
                    told.lock().unwrap().extend(text);
                }
            });
        }
    });
    assert!(points.load(Ordering::SeqCst) > 40, "{points:?}");
    let told = told.into_inner().unwrap();
    assert_eq!(told.len(), 4, "a phase was never told: {told:?}");
}

/// Let the point number `nth` fail. `None`: there are not so many. Returns the first line of
/// what the user reads, if the failure stopped the takeover.
fn fail_at(nth: usize) -> Option<Option<String>> {
    let tmp = old_folder();
    let app = tmp.path();
    let world = World::old(app);
    let before = data(app);
    let failed: Rc<RefCell<Option<String>>> = Rc::default();
    let (mut count, note) = (0, failed.clone());
    let out = hooked(
        move |point| {
            count += 1;
            if count == nth + 1 {
                *note.borrow_mut() = Some(point.to_owned());
                return Err(Error::new(ErrorKind::StorageFull, "disk full"));
            }
            Ok(())
        },
        || world.with(CallerRole::Window, run),
    );
    let point = failed.take()?;
    let mut told = None;
    if let Ok(out) = &out
        && out.state == TakeoverState::Refused
    {
        let text = &out.detail;
        if text.contains("has not changed anything") {
            assert!(world.old_runs(), "{point}: {text}");
        }
        if text.contains("has not changed anything") || text.contains("Your data is unchanged") {
            assert_eq!(before, data(app), "{point}: {text}");
        }
        assert_eq!(
            world.old_runs(),
            text.contains("still runs in the old version"),
            "{point}: {text}"
        );
        assert_eq!(
            !world.old_runs(),
            text.contains("Background earning is off."),
            "{point}: {text}"
        );
        assert!(
            text.contains("Why: ") && text.contains("What to do: "),
            "{text}"
        );
        for dir in copy_folders(app) {
            if text.contains(&dir.display().to_string()) {
                whole(&dir);
            }
        }
        reads_well(text);
        told = text.lines().next().map(str::to_owned);
    }
    world.done();
    assert_taken_over(&world, &point);
    Some(told)
}

/// The old helper has ended, the copy fails: nothing of the old data changes, the user
/// reads what is off, why and what to do, and nothing starts the old helper again.
#[test]
fn a_copy_that_fails_after_the_stop_leaves_the_data_and_the_next_start_tries_again() {
    let tmp = old_folder();
    let app = tmp.path();
    let world = World::old(app);
    let before = data(app);
    let out = hooked(
        |point| match point.starts_with("publish handover-") {
            true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
            false => Ok(()),
        },
        || world.refused(),
    );
    assert_eq!(before, data(app));
    assert_eq!(out.stopped_pids, [HELPER]);
    assert!(!out.published_copy);
    for part in [
        "CashPilotClub stopped the old version. Your data is unchanged.",
        "Background earning is off.",
        "disk full",
        "What to do: ",
        "To try again, close the CashPilotClub window and open CashPilotClub again.",
    ] {
        assert!(out.detail.contains(part), "{part}: {}", out.detail);
    }
    assert!(!world.old_runs());
    assert_eq!(world.events(), ["start old", "fence", "Term 41"]);
    let rec = read_takeover_record(app).unwrap().unwrap();
    assert_eq!(
        (rec.state, rec.detail),
        (TakeoverState::Refused, out.detail)
    );
    world.done();
    assert_taken_over(&world, "the next start");
}

/// What lasts is found before anything stops.
#[test]
fn a_lasting_cause_refuses_before_the_fence_and_the_stop() {
    type Break = fn(&World);
    let causes: [(&str, Break); 5] = [
        ("no_room", |w| w.set(|is| is.free = Some(1_000))),
        ("database_unreadable", |w| {
            let db = w.app.join(DATABASE);
            let mut bytes = fs::read(&db).unwrap();
            let end = bytes.len();
            bytes[end - 4096..].fill(0xff);
            bytes[4096..8192].fill(0xff);
            fs::write(db, bytes).unwrap();
        }),
        ("key", |w| {
            let sealed = cashpilot_desktop_runtime::crypto::encrypt_column_value(
                &cashpilot_desktop_runtime::crypto::MasterKey::generate().unwrap(),
                cashpilot_desktop_runtime::crypto::EncryptedColumn::CredentialsValue,
                b"value",
            )
            .unwrap();
            rusqlite::Connection::open(w.app.join(DATABASE))
                .unwrap()
                .execute(
                    "INSERT INTO credentials(slug,value,updated_at) VALUES ('one',?1,'then')",
                    [sealed],
                )
                .unwrap();
        }),
        ("registration_unknown", |w| {
            w.set(|is| is.registration.as_mut().unwrap().args = vec!["--odd".to_owned()]);
        }),
        ("old_helper_alive", |w| w.set(|is| is.folders_hidden = true)),
    ];
    for (reason, cause) in causes {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        cause(&world);
        let before = data(tmp.path());
        let out = world.refused();
        assert!(
            out.reason.contains(reason) || reason == "no_room" || reason == "key",
            "{reason}: {}",
            out.reason
        );
        assert!(
            out.detail
                .starts_with("CashPilotClub has not changed anything."),
            "{reason}: {}",
            out.detail
        );
        assert_eq!(world.events(), ["start old"], "{reason}");
        assert_eq!(before, data(tmp.path()), "{reason}");
        assert_eq!(copy_folders(tmp.path()), [] as [PathBuf; 0], "{reason}");
        assert_eq!(world.check().exit_code, 1, "{reason}");
    }
}

#[cfg(unix)]
#[test]
fn a_folder_without_write_access_refuses_before_the_fence_and_the_stop() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let folder = tmp.path().join("data");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o500)).unwrap();
    let out = world.start();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(out.state, TakeoverState::Refused);
    assert!(
        out.detail
            .starts_with("CashPilotClub has not changed anything.")
    );
    assert_eq!(world.events(), ["start old"]);
    world.done();
    assert_taken_over(&world, "with write access");
}

#[test]
fn a_helper_that_does_not_end_is_told_and_nothing_is_copied() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.stubborn = true);
    let before = data(tmp.path());
    let out = world.refused();
    assert!(
        out.detail
            .starts_with("CashPilotClub could not finish the stop of the old version. Your data is unchanged.\nBackground earning still runs in the old version."),
        "{}",
        out.detail
    );
    assert_eq!(out.registration, RegistrationStatus::Rewritten);
    assert_eq!(before, data(tmp.path()));
    assert_eq!(copy_folders(tmp.path()), [] as [PathBuf; 0]);
    world.set(|is| is.stubborn = false);
    world.done();
    assert_taken_over(&world, "a helper that ends");
}

/// The service manager would start the old helper again, so the stop comes only after its
/// registration is really ours.
#[test]
fn a_fence_that_fails_or_does_nothing_stops_no_helper() {
    for silent in [false, true] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        world.set(|is| {
            is.fence_fails = !silent;
            is.fence_does_nothing = silent;
        });
        let out = world.refused();
        assert_eq!(out.reason, "registration_failed");
        assert_eq!(world.events(), ["start old", "fence"], "silent: {silent}");
        assert!(world.old_runs());
        world.set(|is| {
            is.fence_fails = false;
            is.fence_does_nothing = false;
        });
        world.done();
        assert_taken_over(&world, "a fence that works");
    }
}

#[test]
fn an_install_that_fails_names_the_copy_and_is_repeated() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.install_fails = true);
    let out = world.refused();
    let [copy] = &copy_folders(tmp.path())[..] else {
        panic!("not one copy");
    };
    assert!(
        out.detail
            .starts_with("CashPilotClub did not finish the update of your data."),
        "{}",
        out.detail
    );
    assert!(
        out.detail.contains(&copy.display().to_string()),
        "{}",
        out.detail
    );
    assert!(out.detail.contains("launchctl said no"));
    world.set(|is| is.install_fails = false);
    world.done();
    assert_taken_over(&world, "an install that works");
}

/// Twenty starts that all fail after the copy leave one copy of the old data, and at most
/// one of what the update already changed.
#[test]
fn starts_that_keep_failing_do_not_fill_the_disk() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.install_fails = true);
    for _ in 0..20 {
        world.refused();
    }
    let kept = copy_folders(tmp.path());
    assert!(kept.len() <= 2, "{kept:?}");
    for copy in kept {
        whole(&copy);
    }
}

#[test]
fn a_new_folder_gets_its_identity_and_no_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let app = tmp.path().join("new");
    let world = World::new(&app, Computer::default());
    let out = world.done();
    assert!(!out.migrated);
    assert_eq!(out.registration, RegistrationStatus::Unchanged);
    assert!(app.join("data/.client_id").exists());
    assert_eq!(copy_folders(&app), [] as [PathBuf; 0]);
    assert_eq!(world.events(), [] as [&str; 0]);
    // What this version writes there next is not old data.
    fs::write(app.join("config.json"), "{}").unwrap();
    assert!(!world.done().migrated);
    assert_eq!(copy_folders(&app), [] as [PathBuf; 0]);
}

/// The old version was set up here and never wrote anything.
#[test]
fn an_old_registration_on_an_empty_folder_is_replaced_without_a_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let world = World::old(tmp.path());
    // The registration alone is enough: its helper does not run now.
    world.set(|is| is.processes.clear());
    world.done();
    assert!(!world.old_runs());
    assert_eq!(
        world.get(|is| is.registration.as_ref().unwrap().exe.clone()),
        OWN
    );
    assert_eq!(copy_folders(tmp.path()), [] as [PathBuf; 0]);
}

/// The record is a note, not a proof: without it, or with a damaged one, the data decides.
#[test]
fn a_lost_or_damaged_record_does_not_start_a_takeover_again() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    let copies_before = copies(tmp.path());
    let path = tmp.path().join("data/takeover.json");
    for content in [None, Some("{\"state\":"), Some("{\"state\":\"new\"}")] {
        match content {
            None => fs::remove_file(&path).unwrap(),
            Some(text) => fs::write(&path, text).unwrap(),
        }
        assert!(!world.done().migrated, "{content:?}");
        assert!(is_done_since(tmp.path(), 0));
        assert_eq!(copies_before, copies(tmp.path()), "{content:?}");
    }
}

/// After the update the copy belongs to the user. Without it the app starts as before, asks
/// nothing and makes no new one, also when the note about the update is gone too.
#[test]
fn a_deleted_copy_never_stops_a_start() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    fs::remove_dir_all(tmp.path().join("backups")).unwrap();
    for record_is_gone in [false, true] {
        if record_is_gone {
            fs::remove_file(tmp.path().join("data/takeover.json")).unwrap();
        }
        let report = world.check();
        assert_eq!((report.exit_code, report.backup_needed), (0, false));
        assert!(!world.done().migrated);
        assert_eq!(copy_folders(tmp.path()), [] as [PathBuf; 0]);
    }
}

/// A start that has nothing to take over needs no room for a copy, and no key.
#[test]
fn a_current_folder_starts_on_a_full_disk() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    world.set(|is| is.free = Some(0));
    assert_eq!(world.check().exit_code, 0);
    assert!(!world.done().migrated);
}

/// A `Done` record does not hide that the old version has worked here again.
#[test]
fn an_old_helper_that_came_back_is_taken_over_again() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    world.set(|is| {
        is.registration = old_computer().registration;
        supervise(is);
    });
    assert!(world.old_runs());
    let out = world.done();
    assert_eq!(out.stopped_pids, [HELPER + 1]);
    assert_taken_over(&world, "the second takeover");

    // Started by hand, without a registration.
    noted_by_the_old_helper(tmp.path());
    world.set(|is| {
        is.registration = None;
        is.processes.insert(77, helper_process(None));
    });
    assert_eq!(world.done().stopped_pids, [77]);
}

/// A job that nothing on disk names any more is replaced, also when that needs a second start.
#[test]
fn an_unloaded_job_without_a_registration_is_replaced() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    noted_by_the_old_helper(tmp.path());
    world.set(|is| {
        is.loaded = is.registration.take();
        is.install_fails = true;
    });
    world.refused();
    assert_eq!(world.get(|is| is.registration.clone()), None);
    assert!(!world.old_runs());
    world.set(|is| is.install_fails = false);
    world.done();
    let job = world.get(|is| is.registration.clone().unwrap());
    assert_eq!(
        job.args,
        ["--daemon", "--data-dir", &tmp.path().display().to_string()]
    );
    assert!(
        !tmp.path()
            .join(".takeover.run/replace-unloaded-job")
            .exists()
    );
    assert_taken_over(&world, "the owed job");
}

fn job(exe: &str, folder: Option<&str>) -> Job {
    Job {
        exe: exe.to_owned(),
        args: vec!["--daemon".to_owned()],
        folder: folder.map(PathBuf::from),
    }
}

/// A folder of this version. Background earning is set up when `registered`.
fn current_folder(registered: bool) -> (tempfile::TempDir, Arc<World>) {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    world.set(|is| {
        if !registered {
            is.registration = None;
        }
        is.events.clear();
        is.job_questions = 0;
    });
    (tmp, world)
}

/// Neither `--check` nor the start changed anything, and both gave the same reason.
fn refused_and_left_alone(world: &World, reason: &str, said: &str) {
    let setup = || {
        world.get(|is| {
            (
                is.registration.clone(),
                is.loaded.clone(),
                is.events.clone(),
            )
        })
    };
    let before = (setup(), data(&world.app), copies(&world.app));
    let report = world.check();
    assert_eq!(report.exit_code, 1, "{report:?}");
    assert_eq!(report.findings[0].code, reason, "{report:?}");
    let out = world.refused();
    assert_eq!(out.reason, reason, "{}", out.detail);
    assert!(out.detail.contains(said), "{}", out.detail);
    assert!(out.detail.contains("launchctl bootout"), "{}", out.detail);
    assert!(
        out.detail
            .starts_with("CashPilotClub has not changed anything."),
        "{}",
        out.detail
    );
    assert_eq!(before, (setup(), data(&world.app), copies(&world.app)));
}

/// An earlier version that does something this one cannot do yet stays, with its helper, and not
/// one file of its folder changes: no lock, no note of this process, no record.
#[test]
fn an_earlier_version_that_can_do_more_stays_as_it_is() {
    let tmp = old_folder();
    let config = r#"{"mode":"follower","pairingRevision":"revision-1"}"#;
    std::fs::write(tmp.path().join("config.json"), config).unwrap();
    let world = World::old(tmp.path());
    let now = || {
        let computer = world.get(|is| (is.registration.clone(), is.events.clone()));
        (computer, picture(&world.app, &|_| false))
    };
    let before = now();
    let report = world.check();
    assert_eq!(report.findings[0].code, "feature_missing", "{report:?}");
    let out = world.refused();
    assert_eq!(out.reason, "feature_missing");
    let next = "https://github.com/GeiserX/CashPilot-Desktop/releases/latest";
    assert!(out.detail.contains(next), "{}", out.detail);
    assert_eq!(before, now());

    // The same folder with the switch for these commands off is taken over.
    let off = r#"{"mode":"follower","pairingRevision":"revision-1","serverCommandsOff":true}"#;
    std::fs::write(tmp.path().join("config.json"), off).unwrap();
    world.done();
}

/// What is not known about such a service could be lost. So the helper does not take over either,
/// and no text tells the user to remove the service.
#[test]
fn a_service_without_docker_keeps_the_earlier_version_for_the_helper_too() {
    for role in [CallerRole::Window, CallerRole::Daemon] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        put(&world, NATIVE, RUNS_WITHOUT_DOCKER);
        let now = || {
            let computer = world.get(|is| (is.registration.clone(), is.events.clone()));
            (computer, picture(&world.app, &|_| false))
        };
        let before = now();
        let out = world.with(role, |ctx| run(ctx).unwrap());
        assert_eq!(out.state, TakeoverState::Refused, "{role:?}");
        assert_eq!(out.reason, "feature_missing", "{role:?}");
        assert!(out.detail.contains(&texts::runs_without_docker()));
        assert!(out.detail.contains(&texts::keep_the_earlier_version()));
        assert_eq!(before, now(), "{role:?}");
        // The user removed it in the earlier version for a reason of their own.
        put(&world, NATIVE, r#"{"entries":{}}"#);
        world.done();
    }
}

fn sql(world: &World, sql: &str) {
    let db = rusqlite::Connection::open(world.app.join(DATABASE)).unwrap();
    db.execute_batch(sql).unwrap();
}

fn put(world: &World, name: &str, text: &str) {
    let path = world.app.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn backup(world: &World, kind: &str) {
    sql(
        world,
        &format!("INSERT INTO state_backups(slug,method,confirmed_at) VALUES ('x','{kind}','')"),
    );
}

/// The service is named after its runtime.
fn deployment(world: &World, runtime: &str) {
    let columns = "slug,container_id,name,image,status,runtime,created_at,updated_at";
    let row = format!("'x{runtime}','','x','i','running','{runtime}','then','then'");
    sql(
        world,
        &format!("INSERT INTO deployments({columns}) VALUES ({row})"),
    );
}

const RECORD: &str = cashpilot_desktop_runtime::takeover::TAKEOVER_STATE_REL;
const ERASE: &str = cashpilot_desktop_runtime::paths::ERASE_MARKER_FILE;
const RESTORE: &str = ".restore-in-progress";
const NATIVE: &str = "native/state.json";
const RUNS_WITHOUT_DOCKER: &str =
    r#"{"entries":{"mysterium":{"pid":41,"binPath":"/x/myst","desired":"running"}}}"#;
/// The earlier version keeps the entry of a service that the user stopped.
const STOPPED_WITHOUT_DOCKER: &str =
    r#"{"entries":{"mysterium":{"pid":0,"binPath":"/x/myst","desired":"stopped"}}}"#;
const JOINED: &str = r#"{"mode":"follower","pairingRevision":"revision-1"}"#;

/// A folder that this version took over.
fn our_own(world: &World) {
    world.done();
    world.set(|is| is.events.clear());
}

/// The program was opened from any folder and never installed.
fn portable(world: &World) {
    world.set(|is| *is = Computer::default());
}

type State = (&'static str, fn(&World), Option<&'static str>);

/// This version manages the Secure VM on Linux, so there it never keeps the app from a start.
const USES_THE_SECURE_VM: Option<&str> = if cfg!(target_os = "linux") {
    None
} else {
    Some("feature_missing")
};

/// Every state of a folder, and why this version may not work there.
const STATES: &[State] = &[
    (
        "no folder",
        |w| {
            portable(w);
            fs::remove_dir_all(&w.app).unwrap()
        },
        None,
    ),
    (
        "a new folder",
        |w| {
            portable(w);
            fs::remove_dir_all(&w.app).unwrap();
            fs::create_dir(&w.app).unwrap()
        },
        None,
    ),
    ("this version", our_own, None),
    (
        "this version, joined to a server",
        |w| {
            our_own(w);
            let mut config: serde_json::Value =
                serde_json::from_slice(&fs::read(w.app.join("config.json")).unwrap()).unwrap();
            config["mode"] = "follower".into();
            config["pairingRevision"] = "revision-1".into();
            put(w, "config.json", &config.to_string());
        },
        None,
    ),
    (
        "this version, with a route of the earlier one",
        |w| {
            our_own(w);
            sql(w, "INSERT INTO routes VALUES ('x',1,'then')")
        },
        Some("feature_missing"),
    ),
    (
        "this version, with a later database",
        |w| {
            our_own(w);
            sql(w, "PRAGMA user_version=9")
        },
        Some("database_incompatible"),
    ),
    ("an earlier version", |_| {}, None),
    ("an earlier version that is portable", portable, None),
    (
        "portable, takes commands",
        |w| {
            portable(w);
            put(w, "config.json", JOINED)
        },
        Some("feature_missing"),
    ),
    (
        "portable, 1.x",
        |w| {
            portable(w);
            put(w, "config.json", r#"{"firstRunComplete":true}"#)
        },
        Some("desktop_1x"),
    ),
    (
        "takes commands",
        |w| put(w, "config.json", JOINED),
        Some("feature_missing"),
    ),
    (
        "a Secure VM is installed",
        |w| w.set(|is| is.secure_vm = true),
        USES_THE_SECURE_VM,
    ),
    (
        "this version, with the Secure VM and without its record",
        |w| {
            our_own(w);
            w.set(|is| is.secure_vm = true);
            fs::remove_file(w.app.join(RECORD)).unwrap()
        },
        USES_THE_SECURE_VM,
    ),
    (
        "this version, with the Secure VM and a damaged record",
        |w| {
            our_own(w);
            w.set(|is| is.secure_vm = true);
            put(w, RECORD, "{")
        },
        USES_THE_SECURE_VM,
    ),
    (
        "a service in the Secure VM",
        |w| {
            sql(
                w,
                "INSERT INTO securevm_placements(slug,state,install_id) VALUES ('x','placed','i')",
            )
        },
        USES_THE_SECURE_VM,
    ),
    (
        "a proxied copy",
        |w| {
            sql(
                w,
                "INSERT INTO proxied_copies(proxy_id,slug,created_at) VALUES (1,'x','then')",
            )
        },
        Some("feature_missing"),
    ),
    (
        "a route",
        |w| sql(w, "INSERT INTO routes VALUES ('x',1,'then')"),
        Some("feature_missing"),
    ),
    (
        "an unfinished restore of a service",
        |w| {
            sql(
                w,
                "INSERT INTO restore_holds(slug,started_at) VALUES ('x','then')",
            )
        },
        Some("feature_missing"),
    ),
    (
        "a backup was exported",
        |w| backup(w, "export"),
        Some("feature_missing"),
    ),
    (
        "a backup was put back",
        |w| backup(w, "restore"),
        Some("feature_missing"),
    ),
    (
        "a backup of another kind",
        |w| backup(w, "of a later version"),
        Some("feature_missing"),
    ),
    (
        "a backup that the user confirmed",
        |w| backup(w, "manual"),
        None,
    ),
    (
        "a node without Docker",
        |w| native::with_node(w, true),
        None,
    ),
    (
        "a node without Docker that is stopped",
        |w| native::with_node(w, false),
        None,
    ),
    (
        "a service without Docker that nobody knows",
        |w| put(w, NATIVE, RUNS_WITHOUT_DOCKER),
        Some("feature_missing"),
    ),
    (
        "a service without Docker that is stopped",
        |w| put(w, NATIVE, STOPPED_WITHOUT_DOCKER),
        Some("feature_missing"),
    ),
    (
        "a service without Docker that is not on its list",
        |w| deployment(w, "native"),
        Some("feature_missing"),
    ),
    (
        "portable, a service without Docker",
        |w| {
            portable(w);
            put(w, NATIVE, STOPPED_WITHOUT_DOCKER)
        },
        Some("feature_missing"),
    ),
    (
        "only a service without Docker",
        |w| {
            portable(w);
            fs::remove_dir_all(&w.app).unwrap();
            put(w, NATIVE, STOPPED_WITHOUT_DOCKER)
        },
        Some("feature_missing"),
    ),
    (
        "this version, with a service without Docker of the earlier one",
        |w| {
            our_own(w);
            put(w, NATIVE, STOPPED_WITHOUT_DOCKER)
        },
        None,
    ),
    (
        "services with Docker, and an empty list of the others",
        |w| {
            put(w, NATIVE, r#"{"entries":{}}"#);
            deployment(w, "docker");
            deployment(w, "")
        },
        None,
    ),
    (
        "a damaged list of the services without Docker",
        |w| put(w, NATIVE, "{"),
        Some("feature_unknown"),
    ),
    (
        "this version, with a damaged list of the services without Docker",
        |w| {
            our_own(w);
            put(w, NATIVE, "{")
        },
        Some("feature_unknown"),
    ),
    #[cfg(unix)]
    (
        "only a link in the place of the list of the services without Docker",
        |w| {
            portable(w);
            fs::remove_dir_all(&w.app).unwrap();
            fs::create_dir_all(w.app.join("native")).unwrap();
            std::os::unix::fs::symlink("none", w.app.join(NATIVE)).unwrap()
        },
        Some("feature_unknown"),
    ),
    (
        "an unknown mode",
        |w| put(w, "config.json", r#"{"mode":"leader"}"#),
        Some("feature_unknown"),
    ),
    (
        "settings of 1.x",
        |w| put(w, "config.json", r#"{"firstRunComplete":true}"#),
        Some("desktop_1x"),
    ),
    (
        "the database of 1.x",
        |w| put(w, "data/desktop.db", ""),
        Some("desktop_1x"),
    ),
    (
        "damaged settings",
        |w| put(w, "config.json", "{"),
        Some("invalid_config"),
    ),
    (
        "a folder in the place of the settings",
        |w| {
            fs::remove_file(w.app.join("config.json")).unwrap();
            fs::create_dir(w.app.join("config.json")).unwrap()
        },
        Some("unsafe_folder"),
    ),
    (
        "a database with two names",
        |w| fs::hard_link(w.app.join(DATABASE), w.app.join("data/other")).unwrap(),
        Some("unsafe_folder"),
    ),
    (
        "an empty database with its WAL",
        |w| {
            put(w, DATABASE, "");
            put(w, &format!("{DATABASE}-wal"), "rows")
        },
        Some("database_unreadable"),
    ),
    (
        "an empty database with its journal",
        |w| {
            put(w, DATABASE, "");
            put(w, &format!("{DATABASE}-journal"), "rows")
        },
        Some("database_unreadable"),
    ),
    (
        "only the WAL of a database",
        |w| {
            fs::remove_file(w.app.join(DATABASE)).unwrap();
            put(w, &format!("{DATABASE}-wal"), "rows")
        },
        Some("database_unreadable"),
    ),
    (
        "a later database",
        |w| sql(w, "PRAGMA user_version=9"),
        Some("database_incompatible"),
    ),
    (
        "a database with one more table",
        |w| sql(w, "CREATE TABLE of_a_later_version (x)"),
        Some("database_incompatible"),
    ),
    (
        "a damaged identity",
        |w| put(w, "data/.client_id", "{"),
        Some("invalid_client_id"),
    ),
    ("a damaged record", |w| put(w, RECORD, "{"), None),
    (
        "an unfinished erase",
        |w| put(w, ERASE, ""),
        Some("uninstall_in_progress"),
    ),
    (
        "an unfinished restore",
        |w| put(w, RESTORE, ""),
        Some("restore_in_progress"),
    ),
    #[cfg(unix)]
    (
        "data behind a link",
        |w| {
            let other = w.app.join("elsewhere");
            fs::rename(w.app.join("data"), &other).unwrap();
            std::os::unix::fs::symlink(&other, w.app.join("data")).unwrap();
        },
        Some("unsafe_folder"),
    ),
    #[cfg(unix)]
    (
        "settings that cannot be read",
        |w| mode(w, "config.json", 0o000),
        Some("invalid_config"),
    ),
    #[cfg(unix)]
    (
        "a database that cannot be written",
        |w| mode(w, DATABASE, 0o400),
        Some("backup_failed"),
    ),
    #[cfg(unix)]
    (
        "only the earlier helper is left to replace, and the database cannot be written",
        |w| {
            let earlier = w.get(Computer::clone);
            our_own(w);
            fs::remove_file(w.app.join(RECORD)).unwrap();
            w.set(|is| *is = earlier);
            mode(w, DATABASE, 0o400)
        },
        Some("backup_failed"),
    ),
];

#[cfg(unix)]
fn mode(world: &World, name: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(world.app.join(name), fs::Permissions::from_mode(mode)).unwrap();
}

/// The setup replaces the program, and then the new one must start. So the setup, `--check` and
/// the start give one answer about each folder. Who is refused keeps everything as it was. Only a
/// folder of this version notes the refusal.
#[test]
fn a_setup_and_the_start_give_one_answer_about_every_folder() {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                while let Some(state) = STATES.get(next.fetch_add(1, Ordering::Relaxed)) {
                    asked_in_every_way(state);
                }
            });
        }
    });
}

fn asked_in_every_way((name, make, refusal): &State) {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    make(&world);
    let now = || {
        let computer = world.get(|is| {
            let setup = (is.registration.clone(), is.loaded.clone());
            (setup, is.processes.clone(), is.events.clone())
        });
        let cannot_be_read = |rel: &str| {
            let path = world.app.join(rel);
            !path.is_dir() && fs::File::open(path).is_err()
        };
        let there = world.app.exists();
        let files = there.then(|| picture(&world.app, &cannot_be_read));
        (computer, files)
    };
    let ours = read_takeover_record(&world.app).is_ok_and(|rec| rec.is_some_and(|r| r.is_ours()));
    let before = now();
    assert_eq!(world.setup_refusal(), *refusal, "{name}: the setup");
    assert_eq!(before, now(), "{name}: the setup changed something");
    let report = world.check();
    let refused = report.findings.iter().find(|f| f.level == "refuse");
    let code = refused.map(|found| found.code.as_str());
    assert_eq!(code, *refusal, "{name}: --check");
    assert_eq!(before, now(), "{name}: --check changed something");

    let out = world.start();
    let code = (out.state != TakeoverState::Done).then_some(out.reason.as_str());
    assert_eq!(code, *refusal, "{name}: the start ({})", out.detail);
    // The start tries to write last, so by then it has noted itself in the folder.
    match *refusal {
        None => {}
        Some("backup_failed") => assert_eq!(before.0, now().0, "{name}"),
        Some(reason)
            if ours
                && ![
                    "unsafe_folder",
                    "uninstall_in_progress",
                    "restore_in_progress",
                ]
                .contains(&reason) =>
        {
            let user_data = |(computer, files): (_, Option<BTreeMap<String, Vec<u8>>>)| {
                let mut files = files.unwrap();
                files.retain(|rel, _| rel != RECORD && !rel.starts_with(".takeover."));
                (computer, files)
            };
            let record = read_takeover_record(&world.app).unwrap().unwrap();
            assert_eq!(record.state, TakeoverState::Refused, "{name}");
            assert!(record.is_ours(), "{name}");
            assert_eq!(
                user_data(before),
                user_data(now()),
                "{name}: the start changed data"
            );
        }
        Some(_) => assert_eq!(before, now(), "{name}: the start changed something"),
    }
}

/// A user of this version joined a server, and one later start gave up on a lock that somebody
/// held too long. The folder is still one of this version, so the next start opens it.
#[test]
fn one_refused_start_never_turns_our_folder_into_an_earlier_one() {
    let (tmp, world) = current_folder(true);
    let path = tmp.path().join("config.json");
    let mut config: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["mode"] = "follower".into();
    config["pairingRevision"] = "revision-1".into();
    config["serverCommandsOff"] = false.into();
    config["serverCommandsChosen"] = true.into();
    fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();

    world.set(|is| is.loaded = Some(job(OLD, None)));
    let lock = cashpilot_backup::MigrateLock::try_acquire(tmp.path()).unwrap();
    *world.migrate_holder.lock().unwrap() = Some((u32::MAX, lock));
    for _ in 0..2 {
        assert_eq!(world.refused().reason, "lock_timeout");
    }
    *world.migrate_holder.lock().unwrap() = None;
    world.done();
    world.set(|is| is.loaded = None);
    world.done();
}

/// Who changes from an earlier version reads once what is missing, also when the background helper
/// was first in the folder. Who begins with this version has nothing to read.
#[test]
fn what_is_missing_is_told_once_after_the_change() {
    for role in [CallerRole::Window, CallerRole::Daemon] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        assert_eq!(news(tmp.path()), None, "nothing was changed yet");
        let out = world.with(role, |ctx| run(ctx).unwrap());
        assert_eq!(out.state, TakeoverState::Done, "{}", out.detail);
        assert!(news(tmp.path()).unwrap().contains("a later 4.0 version"));
        // A start that is refused does not lose it, and the folder stays one of this version.
        world.set(|is| is.registration_unreadable = true);
        world.set(|is| is.loaded = Some(job(OLD, None)));
        world.refused();
        assert_eq!(news(tmp.path()), None, "not before the app opens");
        let record = read_takeover_record(tmp.path()).unwrap().unwrap();
        assert!(record.is_ours() && record.state == TakeoverState::Refused);
        world.set(|is| (is.registration_unreadable, is.loaded) = (false, None));
        world.done();
        assert!(news(tmp.path()).is_some());

        news_are_read(tmp.path()).unwrap();
        assert_eq!(news(tmp.path()), None);
        // The earlier version is opened again, and this one after it.
        world.set(|is| is.registration = old_computer().registration);
        world.set(supervise);
        world.done();
        assert_eq!(news(tmp.path()), None);
    }
    let new = tempfile::tempdir().unwrap();
    World::new(new.path(), Computer::default()).done();
    assert_eq!(news(new.path()), None);
}

/// A start that has nothing to do asks launchd one question about the job, not more.
#[test]
fn a_direct_start_asks_launchd_once_about_the_job() {
    for registered in [false, true] {
        for loaded in [
            None,
            Some(job(OWN, None)),
            Some(job(OWN, Some("/another/folder"))),
        ] {
            let (_tmp, world) = current_folder(registered);
            world.set(|is| is.loaded = loaded.clone());
            assert!(!world.done().migrated, "{registered} {loaded:?}");
            assert_eq!(
                world.get(|is| is.job_questions),
                1,
                "{registered} {loaded:?}"
            );
            assert_eq!(world.get(|is| is.loaded.clone()), loaded, "{registered}");
        }
    }
}

/// launchd keeps a job after its plist is gone or is this version's. The earlier version would
/// come back through it, so it goes although the data needs nothing.
#[test]
fn an_old_job_of_this_folder_is_replaced_although_the_data_is_current() {
    for registered in [false, true] {
        let (tmp, world) = current_folder(registered);
        world.set(|is| is.loaded = Some(job(OLD, None)));
        world.done();
        assert_eq!(world.get(|is| is.loaded.clone()), None, "{registered}");
        let taken_away = if registered { "fence" } else { "unload" };
        assert_eq!(world.events(), [taken_away, "install"]);
        assert_eq!(world.get(|is| is.registration.clone().unwrap().exe), OWN);
        // Nothing is left to do.
        let steps = world.check().planned_steps;
        assert_eq!(steps, ["start with the data as it is"], "{registered}");
        assert_taken_over(&world, &tmp.path().display().to_string());
    }
}

/// The check says what the start will do about the job, and does not touch it.
#[test]
fn the_check_names_the_old_job_that_is_still_loaded() {
    for registered in [false, true] {
        let (_tmp, world) = current_folder(registered);
        world.set(|is| is.loaded = Some(job(OLD, None)));
        let report = world.check();
        assert_eq!(report.exit_code, 0, "{report:?}");
        let step = &report.planned_steps[0];
        assert!(
            step.starts_with("unload the background job of the earlier version")
                && step.contains(OLD),
            "{report:?}"
        );
        assert!(world.get(|is| is.loaded.is_some()), "{registered}");
        assert!(world.events().is_empty(), "{registered}");
    }
}

/// The setup on disk is another folder's, so nothing may be put in the place of the old job.
#[test]
fn an_old_job_of_this_folder_refuses_when_the_setup_is_another_folders() {
    let (_tmp, world) = current_folder(true);
    world.set(|is| {
        is.registration = Some(job(OLD, Some("/another/folder")));
        is.loaded = Some(job(OLD, None));
    });
    refused_and_left_alone(
        &world,
        "registration_failed",
        "still has the background helper",
    );
}

#[test]
fn an_old_job_of_another_folder_is_left_alone() {
    let another = || Some(job(OLD, Some("/another/folder")));
    for registered in [false, true] {
        let (_tmp, world) = current_folder(registered);
        world.set(|is| is.loaded = another());
        assert_eq!(world.check().exit_code, 0, "{registered}");
        world.done();
        assert_eq!(world.get(|is| is.loaded.clone()), another(), "{registered}");
    }
    // Old data is taken over beside it. No setup is written over the other folder's job.
    let tmp = old_folder();
    let world = World::old(tmp.path());
    noted_by_the_old_helper(tmp.path());
    world.set(|is| {
        is.registration = None;
        is.loaded = another();
    });
    assert!(world.done().migrated);
    assert_eq!(world.get(|is| is.loaded.clone()), another());
    assert_eq!(world.get(|is| is.registration.clone()), None);
    // This folder's own setup cannot take its place.
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.loaded = another());
    refused_and_left_alone(&world, "registration_failed", "/another/folder");
}

/// What an earlier attempt still owes is not forgotten beside another folder's job.
#[test]
fn an_owed_setup_waits_while_the_job_of_another_folder_is_loaded() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    noted_by_the_old_helper(tmp.path());
    world.set(|is| {
        is.loaded = is.registration.take();
        is.install_fails = true;
    });
    world.refused();
    world.set(|is| {
        is.install_fails = false;
        is.loaded = Some(job(OLD, Some("/another/folder")));
    });
    world.done();
    assert_eq!(world.get(|is| is.registration.clone()), None);
    let owed = tmp.path().join(".takeover.run/replace-unloaded-job");
    assert!(owed.exists());
}

#[test]
fn a_loaded_job_that_cannot_be_judged_refuses() {
    for registered in [false, true] {
        let (_tmp, world) = current_folder(registered);
        world.set(|is| {
            is.loaded = Some(job(OLD, None));
            is.job_folder_unclear = true;
        });
        refused_and_left_alone(&world, "registration_unknown", "for which data folder");
    }
}

#[test]
fn a_launchd_that_does_not_answer_refuses() {
    for registered in [false, true] {
        let (_tmp, world) = current_folder(registered);
        world.set(|is| is.launchd_silent = true);
        refused_and_left_alone(&world, "registration_failed", "gave no answer in time");
    }
}

/// An attempt that ended before the unload leaves nothing to set up: when the user takes the
/// job away afterwards, it stays away.
#[test]
fn a_job_that_was_not_unloaded_is_not_set_up_again() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    noted_by_the_old_helper(tmp.path());
    world.set(|is| {
        is.loaded = is.registration.take();
        is.unload_fails = true;
    });
    let out = world.refused();
    assert!(out.detail.contains("still loaded"), "{}", out.detail);
    assert!(world.old_runs());
    world.set(|is| {
        is.loaded = None;
        is.processes.clear();
        is.unload_fails = false;
    });
    world.done();
    assert_eq!(world.get(|is| is.registration.clone()), None);
}

/// The note of the unload has its name, and the disk fails before that is safe. Nothing was
/// unloaded, so nothing may say so.
#[test]
fn a_note_of_an_unload_that_could_not_be_saved_is_taken_back() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    noted_by_the_old_helper(tmp.path());
    world.set(|is| is.loaded = is.registration.take());
    set_hook(Some(Box::new(|point| {
        if point == "renamed replace-unloaded-job" {
            return Err(Error::other("the disk failed"));
        }
        Ok(())
    })));
    let out = world.start();
    set_hook(None);
    assert_eq!(out.state, TakeoverState::Refused);
    assert!(out.detail.contains("the disk failed"), "{}", out.detail);
    assert!(world.old_runs());
    let note = tmp.path().join(".takeover.run/replace-unloaded-job");
    assert!(!note.exists());
    // The user takes the job away. It stays away.
    world.set(|is| {
        is.loaded = None;
        is.processes.clear();
    });
    world.done();
    assert_eq!(world.get(|is| is.registration.clone()), None);
}

/// Without a plist the new one still needs its place, and the user must not delete anything
/// because the disk is full.
#[test]
fn the_place_of_the_new_registration_is_tried_before_the_stop() {
    for loaded_only in [true, false] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        noted_by_the_old_helper(tmp.path());
        world.set(|is| {
            is.no_place = true;
            if loaded_only {
                is.loaded = is.registration.take();
            }
        });
        let out = world.refused();
        assert!(out.detail.contains("no space left"), "{}", out.detail);
        assert!(out.detail.contains("Keep the setup"), "{}", out.detail);
        for order in ["rm ", "Delete", "bootout"] {
            assert!(!out.detail.contains(order), "{order}: {}", out.detail);
        }
        assert_eq!(world.events(), ["start old"], "{loaded_only}");
        assert!(world.old_runs());
        world.set(|is| is.no_place = false);
        world.done();
        assert_taken_over(&world, "with a place");
    }
}

/// `--check` and the start give one answer about the registration.
#[test]
fn an_old_registration_with_an_unknown_setting_refuses_everywhere() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.odd_setting = true);
    let report = world.check();
    assert_eq!(report.exit_code, 1, "{:?}", report.findings);
    let out = world.refused();
    assert_eq!(out.reason, "registration_unknown");
    assert_eq!(out.detail, report.findings[0].message);
    assert!(out.detail.contains("Nice=5"), "{}", out.detail);
    assert_eq!(world.events(), ["start old"]);
}

/// A registration that starts a program of this version brings no old version back. When it
/// cannot be judged, it stays as it is, and CashPilot opens.
#[test]
fn a_registration_of_this_version_never_keeps_cashpilot_from_opening() {
    type Change = fn(&mut Computer);
    let odd_args: Change = |is| {
        is.registration.as_mut().unwrap().args = vec!["--daemon".to_owned(), "--odd".to_owned()];
    };
    let odd_setting: Change = |is| is.odd_setting = true;
    for (name, change) in [("arguments", odd_args), ("a setting", odd_setting)] {
        for needs_update in [true, false] {
            let tmp = old_folder();
            let world = World::old(tmp.path());
            if !needs_update {
                world.done();
            }
            world.set(|is| {
                is.processes.clear();
                is.registration.as_mut().unwrap().exe = OWN.to_owned();
                change(is);
            });
            let setup = || world.get(|is| (is.registration.clone(), is.odd_setting));
            let before = setup();
            assert_eq!(world.check().exit_code, 0, "{name} {needs_update}");
            assert_eq!(world.done().migrated, needs_update, "{name}");
            assert_eq!(setup(), before, "{name} {needs_update}");
        }
    }
}

/// A daemon that finished its own start does not look at the folder again.
#[test]
fn a_window_promises_no_try_of_a_daemon() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let mut daemon = helper_process(Some(tmp.path().to_owned()));
    daemon.exe_path = OWN.to_owned();
    fs::create_dir_all(tmp.path().join(".takeover.run")).unwrap();
    fs::write(
        tmp.path().join(".takeover.run/3x-processes.json"),
        r#"{"entries":[{"pid":50,"startTimeMs":1000}],"knownExes":[]}"#,
    )
    .unwrap();
    world.set(|is| {
        is.processes.insert(50, daemon);
        is.no_place = true;
    });
    let out = world.refused();
    assert!(!out.detail.contains("by itself"), "{}", out.detail);
}

/// Another folder's helper and registration are none of our business.
#[test]
fn another_folders_helper_and_registration_stay() {
    let tmp = old_folder();
    let other = tempfile::tempdir().unwrap();
    let world = World::new(
        tmp.path(),
        Computer {
            registration: Some(Job {
                exe: OLD.to_owned(),
                args: vec!["--daemon".to_owned()],
                folder: Some(other.path().to_owned()),
            }),
            processes: BTreeMap::from([(HELPER, helper_process(Some(other.path().to_owned())))]),
            ..Computer::default()
        },
    );
    let registration = world.get(|is| is.registration.clone());
    let out = world.done();
    assert!(out.migrated);
    assert_eq!(out.stopped_pids, [] as [u32; 0]);
    assert_eq!(world.events(), [] as [&str; 0]);
    assert!(world.old_runs());
    assert_eq!(world.get(|is| is.registration.clone()), registration);
}

/// Two starts at the same time: the one that waits gives the answer of the other, and never
/// waits without end.
#[test]
fn a_start_that_waits_passes_on_a_refusal_and_gives_up_in_time() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let lock = fs::File::create(tmp.path().join(".takeover.lock")).unwrap();
    lock.lock().unwrap();
    let record = |at_ms: u64| {
        format!(
            r#"{{"state":"refused","reason":"key_unreadable","detail":"Told by the other.\nWhat to do: Unlock the computer.","at":"","atMs":{at_ms},"registration":"unchanged"}}"#
        )
    };
    world.set(|is| is.holder_record = Some(record(1_001)));
    let out = world.refused();
    assert_eq!(
        (out.reason.as_str(), out.detail.as_str()),
        (
            "key_unreadable",
            "Told by the other.\nWhat to do: Unlock the computer."
        )
    );
    assert!(world.now_ms() < 2_000, "it did not wait for the end");

    // One from before the wait says nothing about this attempt.
    world.set(|is| is.holder_record = Some(record(999)));
    let out = world.refused();
    assert_eq!(out.reason, "lock_timeout");
    assert!(out.detail.contains("Wait a minute"), "{}", out.detail);
    assert_eq!(world.events(), ["start old"]);
    drop(lock);
    world.done();
}

/// A folder that is being removed is not taken over, not even a new lock file is written.
#[test]
fn a_folder_with_an_unfinished_removal_stays_as_it_is() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let marker = tmp.path().join(".cashpilot-erasing");
    fs::write(&marker, "").unwrap();
    let before = picture(tmp.path(), &|_| false);
    let out = world.start();
    assert_eq!(
        (out.state, out.reason.as_str()),
        (TakeoverState::Refused, "uninstall_in_progress"),
        "{out:?}"
    );
    assert_eq!(before, picture(tmp.path(), &|_| false));
    assert_eq!(world.events(), ["start old"]);
    assert_eq!(world.check().exit_code, 1);
    fs::remove_file(marker).unwrap();
    world.done();
}

#[test]
fn a_check_tells_the_steps_and_writes_nothing() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let before = picture(tmp.path(), &|_| false);
    let report = world.check();
    assert_eq!(before, picture(tmp.path(), &|_| false));
    assert_eq!(world.events(), ["start old"]);
    assert_eq!((report.exit_code, report.backup_needed), (0, true));
    let steps = report.planned_steps.join("\n");
    for part in [
        "not /Applications/CashPilot Desktop.app",
        "process 41",
        "test the copy",
    ] {
        assert!(steps.contains(part), "{part}: {steps}");
    }
    world.done();
    let before = picture(tmp.path(), &|_| false);
    let report = world.check();
    assert_eq!((report.exit_code, report.backup_needed), (0, false));
    assert_eq!(report.planned_steps, ["start with the data as it is"]);
    assert_eq!(before, picture(tmp.path(), &|_| false));
}

/// What the app asks before it writes anything into the folder.
#[test]
fn the_app_opens_only_a_new_or_a_current_folder() {
    let tmp = old_folder();
    let env = Env::new();
    let before = picture(tmp.path(), &|_| false);
    let ready_to_open = |app: &Path| ready_to_open(app, &env).map(|(state, _)| state);
    let why = ready_to_open(tmp.path()).unwrap_err();
    assert!(why.contains("Open CashPilotClub again"), "{why}");
    assert_eq!(before, picture(tmp.path(), &|_| false));
    World::old(tmp.path()).done();
    assert_eq!(ready_to_open(tmp.path()), Ok(DataState::Current));
    let new = tempfile::tempdir().unwrap();
    assert_eq!(ready_to_open(new.path()), Ok(DataState::Fresh));
}

/// The app shows this text without the takeover's own form of it.
#[cfg(unix)]
#[test]
fn the_app_gets_every_cause_on_one_line() {
    let tmp = tempfile::tempdir().unwrap();
    for line_break in ["\n", "\r", "\r\n"] {
        let app = tmp.path().join(format!("one{line_break}two"));
        fs::create_dir(&app).unwrap();
        fs::write(app.join("config.json"), "{").unwrap();
        let why = ready_to_open(&app, &Env::new()).map(|_| ()).unwrap_err();
        assert!(why.contains("one two/config.json"), "{why:?}");
        assert!(!why.contains(['\n', '\r']), "{why:?}");
    }
}

/// A daemon has no user who sees a full disk: when each attempt makes another copy and
/// still fails, it stops making them, and says so.
#[test]
fn a_daemon_stops_after_two_copies_in_a_row_that_did_not_help() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.install_fails = true);
    let (attempts, rounds) = (Cell::new(0), Cell::new(0));
    let done = Cell::new(false);
    let result = run_daemon_with_backoff(
        |published_last_time| {
            attempts.set(attempts.get() + 1);
            // The data changes between the attempts, so each needs its own copy.
            add_earning(&tmp.path().join(DATABASE), "new");
            world.set(|is| is.published_last_time = published_last_time);
            let out = world.with(CallerRole::Daemon, run);
            if attempts.get() < 3 {
                let text = &out.as_ref().unwrap().detail;
                assert_eq!(text.contains("by itself"), attempts.get() == 1, "{text}");
            }
            out
        },
        || done.get(),
        |_| {
            rounds.set(rounds.get() + 1);
            if rounds.get() == 30 {
                assert_eq!(attempts.get(), 2);
                assert_eq!(copy_folders(tmp.path()).len(), 2);
                world.set(|is| is.install_fails = false);
                done.set(true);
            }
        },
        Some(100),
    );
    assert_eq!(result, Ok(()));
    assert_eq!(attempts.get(), 3);
}

fn whole(copy: &Path) {
    let app = copy.parent().and_then(Path::parent).unwrap();
    let name = copy.file_name().unwrap().to_str().unwrap();
    verify_backup_readonly(app, name, true).unwrap();
}

/// Taking the job away ends the process that runs for it. launchd may have started a new one
/// since the look, and nobody has proven that one.
#[test]
fn a_helper_started_again_before_the_fence_is_not_ended() {
    for registered in [true, false] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        noted_by_the_old_helper(tmp.path());
        world.set(|is| {
            is.restarts_at_fence = true;
            if !registered {
                is.loaded = is.registration.take();
            }
        });
        let before = data(tmp.path());
        let out = world.refused();
        assert_eq!(out.reason, "old_helper_alive", "{}", out.detail);
        assert!(
            out.detail.starts_with(
                "CashPilotClub has not changed anything.\nBackground earning still runs"
            ),
            "{}",
            out.detail
        );
        assert!(
            out.detail.contains("started the background helper again"),
            "{}",
            out.detail
        );
        assert!(
            world.events().iter().all(|event| event == "start old"),
            "{:?}",
            world.events()
        );
        assert!(world.old_runs());
        assert_eq!(before, data(tmp.path()));
        assert!(
            !tmp.path()
                .join(".takeover.run/replace-unloaded-job")
                .exists()
        );
        world.set(|is| is.restarts_at_fence = false);
        world.done();
        assert_taken_over(&world, "a helper that stays");
    }
}

/// Windows lets nobody read a locked file, not even the process that locked it. What is
/// locked while the copy is made can therefore not be in it. The locks are looked up on the
/// files themselves, so a new lock file that nobody thought of is found here on any system.
#[test]
fn a_file_that_is_locked_during_the_copy_is_not_in_it() {
    fn locked(root: &Path, dir: &Path, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.to_string_lossy();
            if path.is_dir() {
                locked(root, &path, found);
            } else if !name.contains("cashpilot-desktop.db") {
                // Opening and closing a database would drop the locks of SQLite.
                let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
                if matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock)) {
                    let rel = path.strip_prefix(root).unwrap().to_string_lossy();
                    found.insert(rel.replace('\\', "/"));
                }
            }
        }
    }
    let tmp = old_folder();
    let app = tmp.path();
    // Another CashPilot program may hold these at that moment.
    let others = ["pairing.json.lock", "data/.client_id.lock"];
    let world = World::old(app);
    let found: Rc<RefCell<BTreeSet<String>>> = Rc::default();
    let (seen, at) = (found.clone(), app.to_owned());
    let mut held = Vec::new();
    hooked(
        move |point| {
            if point.starts_with("listed ") {
                locked(&at, &at, &mut seen.borrow_mut());
                held.clear();
            } else if point.starts_with("stopped") {
                for name in others {
                    let file = fs::File::create(at.join(name)).unwrap();
                    file.lock().unwrap();
                    held.push(file);
                }
            }
            Ok(())
        },
        || world.done(),
    );
    let found = found.take();
    for name in [".takeover.lock", ".migrate.lock", "config.json.lock"]
        .iter()
        .chain(&others)
    {
        assert!(found.contains(*name), "{name} was not locked: {found:?}");
    }
    let [copy] = &copy_folders(app)[..] else {
        panic!("not one copy");
    };
    let in_copy = picture(copy, &|_| false);
    let both: Vec<_> = found
        .iter()
        .filter(|rel| in_copy.contains_key(*rel))
        .collect();
    assert!(both.is_empty(), "locked, and in the copy: {both:?}");
}

/// The user, or the system, starts the old version again while the copy is made.
#[test]
fn an_old_version_that_comes_back_is_seen_before_the_update_and_before_done() {
    type Back = fn(&mut Computer);
    let process: Back = |is| {
        is.processes.insert(77, helper_process(None));
    };
    let registration: Back = |is| is.registration = old_computer().registration;
    std::thread::scope(|scope| {
        for (at, before_the_update) in [
            ("listed", true),
            ("publish handover-", true),
            ("compared ", true),
            ("committed ", false),
            ("installed ", false),
        ] {
            for (what, back) in [
                ("process", process),
                ("registration", registration),
                ("window", open_old_window),
            ] {
                scope.spawn(move || comes_back(at, before_the_update, what, back));
            }
        }
    });
}

fn comes_back(at: &'static str, before_the_update: bool, what: &str, back: fn(&mut Computer)) {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let before = data(tmp.path());
    let is_back = Cell::new(false);
    let now = world.clone();
    let out = hooked(
        move |point| {
            if point.starts_with(at) && !is_back.replace(true) {
                now.set(back);
            }
            Ok(())
        },
        || world.refused(),
    );
    let text = &out.detail;
    assert!(!is_done_since(tmp.path(), 0), "{at}, {what}: {text}");
    assert_eq!(
        text.contains("The old version was opened again, and background earning runs in it."),
        what == "process",
        "{at}, {what}: {text}"
    );
    assert_eq!(
        text.contains("Your data is unchanged."),
        before_the_update,
        "{at}, {what}: {text}"
    );
    only_an_older_copy_is_named(tmp.path(), text);
    if before_the_update {
        let settings = |data: &BTreeMap<String, Vec<u8>>| data["config.json"].clone();
        assert_eq!(
            settings(&before),
            settings(&data(tmp.path())),
            "{at}, {what}"
        );
        assert!(matches!(
            data_state(tmp.path(), &Env::new(), None),
            Ok(DataState::NeedsUpdate(why)) if why.iter().any(|w| w.contains("database"))
        ));
    }
    assert!(!world.events().contains(&"Term 77".to_owned()));
    if what == "registration" {
        // It is reported, and not written over.
        let starts = world.get(|is| is.registration.as_ref().map(|job| job.exe.clone()));
        assert_eq!(starts.as_deref(), Some(OLD), "{at}");
    }
    if what == "window" {
        world.set(|is| is.processes.remove(&77));
    }
    world.done();
    assert_taken_over(&world, &format!("{at}, {what}"));
}

/// The text names the one copy, and says that later changes may be missing in it.
fn only_an_older_copy_is_named(app: &Path, text: &str) {
    let [copy] = &copy_folders(app)[..] else {
        panic!("not one copy: {text}");
    };
    assert!(text.contains(&copy.display().to_string()), "{text}");
    assert!(text.contains("later changes may be missing"), "{text}");
    assert!(!text.contains("into an empty folder"), "{text}");
}

/// An old window that was closed again right after it was seen may have changed the data.
#[test]
fn an_old_window_that_closed_again_leaves_no_copy_of_the_data_as_it_is() {
    for at in ["committed ", "installed "] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        let now = world.clone();
        let out = hooked(
            move |point| {
                if point.starts_with(at) {
                    now.set(|is| {
                        open_old_window(is);
                        is.ends_after_a_look = Some(77);
                    });
                }
                Ok(())
            },
            || world.refused(),
        );
        assert!(!world.old_runs(), "{at}");
        let text = &out.detail;
        assert!(text.contains("Background earning is off."), "{at}: {text}");
        only_an_older_copy_is_named(tmp.path(), text);
    }
}

/// A step after the update fails, and the setup starts the old version again although none
/// runs: one ran since the comparison. Without that, the copy is the data before the update.
#[test]
fn a_registration_that_came_back_leaves_no_copy_of_the_data_as_it_is() {
    for at in ["committed ", "installed "] {
        for is_back in [true, false] {
            let tmp = old_folder();
            let world = World::old(tmp.path());
            let now = world.clone();
            let out = hooked(
                move |point| {
                    if !point.starts_with(at) {
                        return Ok(());
                    }
                    if is_back {
                        now.set(|is| is.registration = old_computer().registration);
                    }
                    Err(Error::new(ErrorKind::StorageFull, "disk full"))
                },
                || world.refused(),
            );
            let text = &out.detail;
            assert!(text.contains("disk full"), "{at}: {text}");
            assert!(text.contains("Background earning is off."), "{at}: {text}");
            if is_back {
                only_an_older_copy_is_named(tmp.path(), text);
            } else {
                assert!(text.contains("into an empty folder"), "{at}: {text}");
            }
        }
    }
}

/// The update is done, another program changes the settings, and then a step fails.
#[test]
fn settings_that_change_after_the_update_leave_no_copy_of_the_data_as_it_is() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let config = tmp.path().join("config.json");
    let out = hooked(
        move |point| {
            if !point.starts_with("installed ") {
                return Ok(());
            }
            fs::write(&config, r#"{"timezone":"Asia/Tokyo"}"#).unwrap();
            Err(Error::new(ErrorKind::StorageFull, "disk full"))
        },
        || world.refused(),
    );
    assert!(out.detail.contains("disk full"), "{}", out.detail);
    only_an_older_copy_is_named(tmp.path(), &out.detail);
}

/// Only the copy that holds the data as it was is offered. One of an earlier try is named
/// with what it lacks.
#[test]
fn an_older_copy_is_never_offered_in_place_of_the_data() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.install_fails = true);
    world.refused();
    let [older] = &copy_folders(tmp.path())[..] else {
        panic!("not one copy");
    };
    add_earning(&tmp.path().join(DATABASE), "later");
    let out = hooked(
        |point| match point.starts_with("restore ") {
            true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
            false => Ok(()),
        },
        || world.refused(),
    );
    let text = &out.detail;
    assert!(text.contains(&older.display().to_string()), "{text}");
    assert!(text.contains("later changes may be missing"), "{text}");
    assert!(!text.contains("into an empty folder"), "{text}");
    world.set(|is| is.install_fails = false);
    world.done();
}

/// The name of a copy is given before its folder is synced. It fills the disk also when the
/// sync fails, so it counts for the limit of the daemon.
#[test]
fn a_copy_that_got_its_name_counts_also_when_a_later_step_fails() {
    for (at, counts) in [("published handover-", true), ("publish handover-", false)] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        let out = hooked(
            move |point| match point.starts_with(at) {
                true => Err(Error::other("the disk is gone")),
                false => Ok(()),
            },
            || world.refused(),
        );
        assert_eq!(copy_folders(tmp.path()).len(), usize::from(counts), "{at}");
        assert_eq!(out.published_copy, counts, "{at}");
        world.done();
        assert_taken_over(&world, at);
    }
}

/// The copy is made, a row is added, and then a step before the comparison fails. The copy
/// lacks that row, so it is not offered as the data.
#[test]
fn a_copy_that_was_not_compared_with_the_data_is_not_offered_as_the_data() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let database = tmp.path().join(DATABASE);
    let (added, mut made) = (Cell::new(false), 0);
    let out = hooked(
        move |point| {
            if point.starts_with("published handover-") {
                add_earning(&database, "late");
                added.set(true);
            }
            // The folder for the comparison.
            made += usize::from(added.get() && point.starts_with("mkdir copy-"));
            match made {
                1 => Err(Error::new(ErrorKind::PermissionDenied, "no")),
                _ => Ok(()),
            }
        },
        || world.refused(),
    );
    let [copy] = &copy_folders(tmp.path())[..] else {
        panic!("not one copy");
    };
    let text = &out.detail;
    assert!(text.contains(&copy.display().to_string()), "{text}");
    assert!(text.contains("later changes may be missing"), "{text}");
    assert!(!text.contains("into an empty folder"), "{text}");
    world.done();
}

/// The settings change right after the first copy and are put back before the second one,
/// which then finds the first copy equal. This try has made a copy all the same.
#[test]
fn a_copy_counts_also_when_the_same_try_uses_it_again() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.install_fails = true);
    let config = tmp.path().join("config.json");
    let kept = fs::read(&config).unwrap();
    let copied = Rc::new(Cell::new(0));
    let (tries, mut removed) = (Rc::clone(&copied), 0);
    let out = hooked(
        move |point| {
            tries.set(tries.get() + usize::from(point.starts_with("listed ")));
            if point.starts_with("published handover-") {
                fs::write(&config, r#"{"timezone":"Europe/Paris"}"#).unwrap();
                removed = 0;
            } else if point == "removed owner" {
                // First the folder of the copy goes, then the one of the comparison.
                removed += 1;
                if removed == 2 && tries.get() == 1 {
                    fs::write(&config, &kept).unwrap();
                }
            }
            Ok(())
        },
        || world.refused(),
    );
    assert_eq!(
        copied.get(),
        2,
        "the comparison did not ask for a second copy"
    );
    assert_eq!(copy_folders(tmp.path()).len(), 1);
    assert!(out.published_copy, "{}", out.detail);
    world.set(|is| is.install_fails = false);
    world.done();
}

/// A full disk can keep the refusal out of the record. The `Done` of an earlier takeover is
/// still there then, and must not send the daemon into another copy.
#[test]
fn an_old_done_is_no_answer_to_a_refusal_that_was_not_written() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    let since = world.now_ms() + 1;
    assert!(is_done_since(tmp.path(), since - 1));
    assert!(!is_done_since(tmp.path(), since));
}

/// The rest of a killed try fills the disk, so not even the list of our processes can be
/// written. The next start removes the rest first.
#[test]
fn a_full_disk_never_keeps_us_from_removing_our_own_leftovers() {
    let (tmp, kills) = (old_folder(), tempfile::tempdir().unwrap());
    let folder = kills.path().join("app");
    let next = killed_at(&World::old(tmp.path()), "restore ", &folder);
    let left = fs::read_dir(folder.join(".takeover.run"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("copy-")
        })
        .expect("the rest of a try");
    let gone = left.clone();
    hooked(
        move |point| match point.starts_with("write ") && gone.exists() {
            true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
            false => Ok(()),
        },
        || next.done(),
    );
    assert!(!left.exists());
    assert_taken_over(&next, "a full disk");
}

/// The window and the daemon note themselves before anything else, and that needs room too.
#[test]
fn a_full_disk_never_keeps_the_start_from_making_room() {
    let (tmp, kills) = (old_folder(), tempfile::tempdir().unwrap());
    let folder = kills.path().join("app");
    killed_at(&World::old(tmp.path()), "restore ", &folder);
    let left = |folder: &Path| {
        fs::read_dir(folder.join(".takeover.run"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.is_dir())
    };
    let gone = left(&folder).expect("the rest of a try");
    enter_folder(&folder, true).unwrap();
    assert!(gone.exists(), "a start that only reads removed something");
    let full = gone.clone();
    hooked(
        move |point| match point.starts_with("write ") && full.exists() {
            true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
            false => Ok(()),
        },
        || enter_folder(&folder, false).unwrap(),
    );
    assert!(!gone.exists());
}

/// A kill leaves the private copy of the database in the temporary folder.
#[test]
fn the_private_copy_of_a_killed_start_is_removed() {
    // In a process with a temporary folder of its own. The shared one has other tests' files.
    const CHILD: &str = "CASHPILOT_TEST_OWN_TEMP_FOLDER";
    if std::env::var_os(CHILD).is_none() {
        let own = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "the_private_copy_of_a_killed_start_is_removed"]);
        for name in [CHILD, "TMPDIR", "TMP", "TEMP"] {
            child.env(name, own.path());
        }
        let out = child.output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    let temp = std::env::temp_dir();
    assert_eq!(
        Some(&temp),
        std::env::var_os(CHILD).map(PathBuf::from).as_ref()
    );
    // No system gives this process ID.
    let dead = temp.join(format!("cashpilot-preflight-{}-00112233445566aa", i32::MAX));
    let lives = temp.join(format!(
        "cashpilot-preflight-{}-00112233445566aa",
        std::process::id()
    ));
    let other = temp.join(format!("cashpilot-preflight-{}-notes", i32::MAX));
    for dir in [&dead, &lives, &other] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("cashpilot-desktop.db"), "rows").unwrap();
    }
    let tmp = old_folder();
    World::old(tmp.path()).done();
    let left = [&dead, &lives, &other].map(|dir| dir.exists());
    let _ = fs::remove_dir_all(&lives);
    let _ = fs::remove_dir_all(&other);
    assert_eq!(left, [false, true, true]);
}

/// SQLite itself runs out of room in the private copy while it replays a cut-off write.
#[test]
fn no_room_to_replay_the_private_copy_is_no_damaged_database() {
    let tmp = old_folder();
    interrupt_a_write(&tmp.path().join(DATABASE));
    let world = World::old(tmp.path());
    let before = data(tmp.path());
    let out = hooked(
        |point| match point.starts_with("replay ") {
            true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
            false => Ok(()),
        },
        || world.refused(),
    );
    let text = &out.detail;
    assert!(
        text.contains("Make room on the disk of the temporary folder"),
        "{text}"
    );
    assert!(!text.contains("damaged"), "{text}");
    // The cut-off write is still beside the database, as it was.
    assert!(before.keys().any(|name| name.ends_with("-journal")));
    assert_eq!(before, data(tmp.path()));
    world.done();
}

/// The private copy of the database lies in the temporary folder of the system. It can fill
/// up while the copy is made, and later while its tables are read.
#[test]
fn a_full_temporary_folder_is_named_and_is_no_damaged_database() {
    for at in ["stage ", "validate "] {
        a_full_temporary_folder(at);
    }
}

fn a_full_temporary_folder(at: &'static str) {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let out = hooked(
        move |point| match point.starts_with(at) {
            true => Err(Error::new(ErrorKind::StorageFull, "disk full")),
            false => Ok(()),
        },
        || world.refused(),
    );
    let text = &out.detail;
    assert_eq!(world.events(), ["start old"]);
    assert!(
        text.contains("Make room on the disk of the temporary folder"),
        "{text}"
    );
    assert!(
        text.contains(&std::env::temp_dir().display().to_string()),
        "{text}"
    );
    assert!(
        !text.contains("damaged") && !text.contains("backup of the database"),
        "{text}"
    );
    world.done();
}

/// A second database in the folder goes into the copy too, and there it must be whole.
#[test]
fn a_damaged_second_database_is_found_before_the_stop() {
    let tmp = old_folder();
    let second = tmp.path().join("data").join("cashpilot.db");
    fs::copy(tmp.path().join(DATABASE), &second).unwrap();
    let mut bytes = fs::read(&second).unwrap();
    let end = bytes.len();
    bytes[end - 4096..].fill(0xff);
    bytes[4096..8192].fill(0xff);
    fs::write(&second, bytes).unwrap();
    let world = World::old(tmp.path());
    let out = world.refused();
    assert_eq!(out.reason, "database_unreadable", "{}", out.detail);
    // The text shows the resolved folder, which can have another name than ours.
    let named = Path::new("data").join("cashpilot.db").display().to_string();
    assert!(
        out.detail.contains(&named) && !out.detail.contains("cashpilot-desktop.db"),
        "not {}: {}",
        second.display(),
        out.detail
    );
    assert_eq!(world.events(), ["start old"]);
    assert!(
        !tmp.path().join(".migrate.lock").exists(),
        "a refused check left a lock file"
    );
    fs::remove_file(second).unwrap();
    world.done();
}

/// A restore holds the lock of the data. The takeover waits for it, for a limited time, and
/// stops nothing meanwhile.
#[test]
fn a_takeover_waits_for_the_lock_of_the_data_and_gives_up_in_time() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let hold = |waits: u32| {
        let lock = cashpilot_backup::MigrateLock::try_acquire(tmp.path()).unwrap();
        *world.migrate_holder.lock().unwrap() = Some((waits, lock));
    };
    hold(u32::MAX);
    let before = data(tmp.path());
    let out = world.refused();
    assert_eq!(out.reason, "lock_timeout");
    assert!(out.detail.contains(".migrate.lock"), "{}", out.detail);
    assert_eq!(world.events(), ["start old"]);
    assert_eq!(before, data(tmp.path()));
    *world.migrate_holder.lock().unwrap() = None;
    hold(3);
    world.done();
    assert!(
        world.migrate_holder.lock().unwrap().is_none(),
        "it did not wait"
    );
    assert_taken_over(&world, "after the restore");
}

/// An earlier version does not know a folder argument: which folder it serves is not what
/// its registration says.
#[test]
fn an_old_registration_with_a_folder_argument_is_not_trusted() {
    for folder in ["this", "/another/folder"] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        let folder = match folder {
            "this" => tmp.path().display().to_string(),
            other => other.to_owned(),
        };
        world.set(|is| {
            is.processes.clear();
            is.registration.as_mut().unwrap().args = vec![
                "--daemon".to_owned(),
                "--data-dir".to_owned(),
                folder.clone(),
            ];
        });
        let events = world.events();
        let out = world.refused();
        assert_eq!(out.reason, "registration_unknown", "{}", out.detail);
        assert!(out.detail.contains(&folder), "{}", out.detail);
        assert_eq!(world.events(), events);
    }
}

/// Three different things that cannot be read, and only the list may be deleted.
#[test]
fn each_note_that_cannot_be_read_has_its_own_steps() {
    let next = |break_it: &dyn Fn(&Path)| {
        let tmp = old_folder();
        fs::create_dir(tmp.path().join(".takeover.run")).unwrap();
        break_it(&tmp.path().join(".takeover.run"));
        World::old(tmp.path()).refused().detail
    };
    let list = next(&|run| fs::write(run.join("3x-processes.json"), "not json").unwrap());
    assert!(
        list.contains("elete") && list.contains("3x-processes.json"),
        "{list}"
    );
    let unfinished = next(&|run| fs::write(run.join("fenced-from.json"), "not json").unwrap());
    assert!(unfinished.contains("fenced-from.json"), "{unfinished}");
    assert!(!unfinished.contains("elete"), "{unfinished}");

    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.set(|is| is.registration_unreadable = true);
    let registration = world.refused().detail;
    let keep = ["Keep this file", "Keep this task"];
    assert!(
        keep.iter().any(|words| registration.contains(words)),
        "{registration}"
    );
    assert!(!registration.contains("elete"), "{registration}");
    assert_eq!(world.events(), ["start old"]);
}

/// The setup may be whole when its folder cannot be read just now, so the user keeps it. The
/// text names the file that cannot be read.
#[test]
fn a_setup_whose_folder_cannot_be_read_now_is_kept() {
    let another = tempfile::tempdir().unwrap();
    let list = another
        .path()
        .join(".takeover.run")
        .join("3x-processes.json");
    fs::create_dir(list.parent().unwrap()).unwrap();
    fs::write(&list, "not json").unwrap();
    let drop_in = Path::new("/home/a/.config/systemd/user/helper.service.d/override.conf");
    for unread in ["environment", "list of another folder", "drop-in"] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        world.set(|is| {
            if unread == "environment" {
                is.environment_unreadable = true;
            } else if unread == "drop-in" {
                is.os = Some(TargetOs::Linux);
                is.drop_in = Some(drop_in.to_owned());
            } else if unread == "list of another folder" {
                let folder = another.path().display().to_string();
                let args = &mut is.registration.as_mut().unwrap().args;
                args.extend(["--data-dir".to_owned(), folder]);
            }
        });
        let report = world.check();
        let out = world.refused();
        assert_eq!(out.reason, "registration_failed", "{}", out.detail);
        assert_eq!(out.detail, report.findings[0].message);
        let next = out.detail.split("What to do: ").nth(1).unwrap();
        let named = match unread {
            "environment" => "Keep this file".to_owned(),
            "drop-in" => format!("may read {}. This file", drop_in.display()),
            _ => format!("delete {}:", list.display()),
        };
        assert!(next.contains(&named), "{unread}: {next}");
        // The setup itself is whole: no step looks for a fault in it.
        assert_eq!(
            next.contains(".plist") || next.contains("systemctl --user cat"),
            unread == "environment",
            "{unread}: {next}"
        );
        assert!(!out.detail.contains("; rm "), "{}", out.detail);
        assert_eq!(world.events(), ["start old"]);
        // One of this version keeps nobody from opening CashPilot.
        world.set(|is| {
            is.processes.clear();
            is.registration.as_mut().unwrap().exe = OWN.to_owned();
        });
        world.done();
    }
}

/// The user moved CashPilot, or opened a second copy of it.
#[test]
fn another_copy_of_this_version_is_named_and_the_setup_stays() {
    const HERE: &str = "/Applications/Here/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    let registration = world.get(|is| is.registration.clone());
    world.set(|is| {
        is.runs_from = Some(HERE);
        is.events.clear();
    });
    let report = world.check();
    assert_eq!(report.exit_code, 2, "{:?}", report.findings);
    let text = &report.findings[0].message;
    assert!(text.contains(OWN), "{text}");
    assert!(
        text.contains("/Applications/Here/CashPilot.app. "),
        "{text}"
    );
    assert!(text.contains("not there now"), "{text}");
    assert!(!text.contains("Settings"), "{text}");
    world.done();
    assert_eq!(world.get(|is| is.registration.clone()), registration);
    assert_eq!(world.events(), [""; 0]);

    // The other copy is still there.
    let other = tmp.path().join("other-copy");
    fs::write(&other, b"").unwrap();
    let other = other.display().to_string();
    let list = tmp.path().join(".takeover.run/3x-processes.json");
    fs::write(
        &list,
        format!(r#"{{"entries":[],"knownExes":[{other:?}]}}"#),
    )
    .unwrap();
    world.set(|is| is.registration.as_mut().unwrap().exe = other.clone());
    let text = world.with(CallerRole::Window, earning_note).unwrap();
    assert!(text.contains("another copy"), "{text}");
    assert!(text.contains(&other), "{text}");
}

/// The data needs an update, and background earning starts another copy of this version. The
/// data is updated, the setup and its job stay, and the user reads the same as at any start.
#[test]
fn an_update_of_the_data_leaves_the_setup_of_another_copy() {
    const OTHER: &str = "/Applications/Other/cashpilot-desktop";
    let systems = if cfg!(windows) {
        [TargetOs::MacOs, TargetOs::Windows]
    } else {
        [TargetOs::MacOs, TargetOs::Linux]
    };
    for os in systems {
        for (what, old_helper, on_a_disk_image) in [
            ("old data", false, false),
            ("an old helper", true, false),
            ("this copy is on a disk image", false, true),
        ] {
            let what = format!("{what}, {os:?}");
            let tmp = old_folder();
            let world = World::old(tmp.path());
            let run = tmp.path().join(".takeover.run");
            fs::create_dir(&run).unwrap();
            let list = format!(r#"{{"entries":[],"knownExes":[{OTHER:?}]}}"#);
            fs::write(run.join("3x-processes.json"), list).unwrap();
            if old_helper {
                noted_by_the_old_helper(tmp.path());
            }
            world.set(|is| {
                is.os = Some(os);
                is.on_a_disk_image = on_a_disk_image;
                if !old_helper {
                    is.processes.clear();
                }
                is.registration.as_mut().unwrap().exe = OTHER.to_owned();
                is.loaded = is.registration.clone();
                is.events.clear();
            });
            let setup = || world.get(|is| (is.registration.clone(), is.loaded.clone()));
            let before = setup();
            let note = world.with(CallerRole::Window, earning_note);
            assert!(note.as_ref().is_some_and(|n| n.contains(OTHER)), "{what}");
            let out = world.done();
            assert!(out.migrated, "{what}");
            assert_eq!(out.registration, RegistrationStatus::Unchanged, "{what}");
            assert_eq!(setup(), before, "{what}");
            let stopped: &[&str] = if old_helper { &["Term 41"] } else { &[] };
            assert_eq!(world.events(), stopped, "{what}");
            assert_eq!(world.with(CallerRole::Window, earning_note), note, "{what}");
            // The next start finds nothing left to do.
            assert!(!world.done().migrated, "{what}");
            assert_eq!(setup(), before, "{what}");
        }
    }
    // A job of the old version that launchd still has loaded refuses all the same.
    let tmp = old_folder();
    let world = World::old(tmp.path());
    let run = tmp.path().join(".takeover.run");
    fs::create_dir(&run).unwrap();
    let list = format!(r#"{{"entries":[],"knownExes":[{OTHER:?}]}}"#);
    fs::write(run.join("3x-processes.json"), list).unwrap();
    world.set(|is| {
        is.processes.clear();
        is.loaded = is.registration.clone();
        is.registration.as_mut().unwrap().exe = OTHER.to_owned();
    });
    assert_eq!(world.refused().reason, "registration_failed");
}

/// On Windows each read of the setup starts a PowerShell. A start with nothing to take over
/// reads it once per step, and again where it may have changed: after the look at all the
/// programs, after the lock, before the write and after it.
#[test]
fn a_start_reads_the_setup_only_once_per_step() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    let named = ["--data-dir".to_owned(), tmp.path().display().to_string()];
    for (what, args, names_its_folder, window, check, daemon) in [
        ("not set up", None, false, 4, 1, 3),
        ("plain", Some(&[][..]), false, 6, 1, 5),
        ("names the folder", Some(&named[..]), false, 6, 1, 5),
        ("both name the folder", Some(&named[..]), true, 6, 1, 5),
    ] {
        world.set(|is| {
            is.names_its_folder = names_its_folder;
            is.registration = args.map(|args| Job {
                exe: OWN.to_owned(),
                args: [&["--daemon".to_owned()], args].concat(),
                folder: None,
            });
        });
        let reads = |act: &dyn Fn()| {
            world.set(|is| is.reads = 0);
            act();
            world.get(|is| is.reads)
        };
        let start = |role| assert_eq!(world.with(role, run).unwrap().state, TakeoverState::Done);
        let counted = (
            reads(&|| {
                start(CallerRole::Window);
                assert_eq!(world.with(CallerRole::Window, earning_note), None);
            }),
            reads(&|| assert_eq!(world.check().exit_code, 0)),
            reads(&|| start(CallerRole::Daemon)),
        );
        assert_eq!(counted, (window, check, daemon), "{what}");
        // The Windows setup waits two minutes for its answer.
        let setup = reads(&|| assert_eq!(world.setup_refusal(), None));
        assert_eq!(setup, 1, "{what}: the setup");
    }
}

/// The start has read its own setup. What stands there once it has the lock counts.
#[test]
fn a_setup_changed_before_the_lock_is_left_alone() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    let others = Some(Job {
        exe: OLD.to_owned(),
        args: ["--daemon", "--data-dir", "/another/folder"]
            .map(str::to_owned)
            .into(),
        folder: None,
    });
    world.set(|is| {
        is.events.clear();
        is.changed_before_the_lock = others.clone();
    });
    world.done();
    assert_eq!(world.get(|is| is.registration.clone()), others);
    assert_eq!(world.events(), [""; 0]);
}

/// The start could read the setup when it made its plan, and cannot any more once it has the lock.
/// It writes nothing from what it has read before.
#[test]
fn a_setup_that_cannot_be_read_after_the_plan_is_left_alone() {
    for current in [false, true] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        if current {
            world.done();
        }
        let before = world.set(|is| {
            is.events.clear();
            is.unreadable_before_the_lock = true;
            is.registration.clone()
        });
        assert!(before.is_some());
        let out = world.start();
        assert!(world.get(|is| is.registration_unreadable), "no lock taken");
        assert_eq!(world.get(|is| is.registration.clone()), before);
        assert_eq!(world.events(), [""; 0]);
        if !current {
            assert_eq!(out.state, TakeoverState::Refused);
            assert!(world.old_runs());
        }
    }
}

/// On Windows a computer that gives no answer takes the whole limit of each read.
#[test]
fn a_check_asks_once_for_a_setup_that_cannot_be_read() {
    for current in [false, true] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        if current {
            world.done();
        }
        world.set(|is| {
            is.registration_unreadable = true;
            is.reads = 0;
        });
        let report = world.check();
        assert_eq!(report.exit_code, 1, "{report:?}");
        assert_eq!(world.get(|is| is.reads), 1, "current: {current}");
        world.set(|is| is.reads = 0);
        assert!(world.setup_refusal().is_some());
        assert_eq!(world.get(|is| is.reads), 1, "the setup, current: {current}");
    }
}

/// The steps of the note replace a program, so the setup must surely serve this folder.
#[test]
fn a_setup_that_may_serve_another_folder_gets_no_note_to_replace_its_program() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    world.set(|is| is.runs_from = Some("/Applications/Here/cashpilot-desktop"));
    assert!(world.with(CallerRole::Window, earning_note).is_some());
    type Change = fn(&mut Computer);
    let unclear: [(&str, Change); 3] = [
        ("arguments", |is| {
            is.registration.as_mut().unwrap().args.push("--odd".into());
        }),
        ("environment", |is| is.environment_unreadable = true),
        ("another folder", |is| {
            is.registration.as_mut().unwrap().folder = Some("/another/folder".into());
        }),
    ];
    let clear = world.get(Computer::clone);
    for (what, change) in unclear {
        world.set(|is| {
            *is = clear.clone();
            change(is);
        });
        assert_eq!(world.with(CallerRole::Window, earning_note), None, "{what}");
        assert_eq!(world.check().exit_code, 0, "{what}");
    }
}

/// Windows does not replace a program that runs, and closing the window does not end the
/// helper.
#[test]
fn the_note_on_another_copy_ends_its_helper_first_on_windows() {
    let text = |os, is_there| {
        earning_uses_another_copy(os, r"C:\A\CashPilot.exe", is_there, r"C:\B\CashPilot.exe")
    };
    let windows = text(TargetOs::Windows, true);
    let at = |part: &str| windows.find(part).unwrap_or_else(|| panic!("{windows}"));
    assert!(at("close CashPilotClub") < at("end the background helper"));
    assert!(at("end the background helper") < at("put this copy"));
    assert!(windows.contains("Task Manager"), "{windows}");
    for (os, is_there) in [
        (TargetOs::MacOs, true),
        (TargetOs::Linux, true),
        (TargetOs::Windows, false),
    ] {
        let text = text(os, is_there);
        assert!(!text.contains("Task Manager"), "{text}");
        assert!(text.contains("close CashPilotClub,"), "{text}");
    }
}

/// An update puts the new file at the same place, whatever version noted that place first.
#[test]
fn an_update_at_the_same_place_is_no_moved_copy() {
    let tmp = old_folder();
    let world = World::old(tmp.path());
    world.done();
    let list = tmp.path().join(".takeover.run/3x-processes.json");
    fs::create_dir_all(list.parent().unwrap()).unwrap();
    fs::write(&list, format!(r#"{{"entries":[],"knownExes":[{OWN:?}]}}"#)).unwrap();
    assert_eq!(world.with(CallerRole::Window, earning_note), None);
    let report = world.check();
    assert_eq!(report.exit_code, 0, "{:?}", report.findings);
}

/// The first start of this version is an update, not a move, wherever the earlier version is
/// and whatever its file is called.
#[test]
fn the_first_update_from_an_earlier_version_is_no_moved_copy() {
    for old in [
        OLD,
        "/Users/u/Downloads/CashPilot-Desktop-macos-arm64",
        "/Applications/CashPilot Desktop.app/Contents/MacOS/CashPilot Desktop",
        "/Applications/New/other-name",
    ] {
        let tmp = old_folder();
        let world = World::old(tmp.path());
        world.set(|is| {
            is.processes.clear();
            is.registration.as_mut().unwrap().exe = old.to_owned();
        });
        assert_eq!(world.with(CallerRole::Window, earning_note), None, "{old}");
        world.done();
        let now = world.get(|is| is.registration.clone()).unwrap();
        assert_eq!(now.exe, OWN, "{old}");
        assert_eq!(world.with(CallerRole::Window, earning_note), None, "{old}");
        assert_eq!(world.check().exit_code, 0, "{old}");
    }
}

/// macOS runs a new download from a random place, and a disk image is ejected.
#[test]
fn a_place_that_does_not_last_is_never_registered() {
    const RANDOM: &str = "/private/var/folders/x/T/AppTranslocation/1F2E/d/CashPilot.app/Contents/MacOS/cashpilot-desktop";
    for (runs_from, on_a_disk_image) in [(Some(RANDOM), false), (None, true)] {
        for loaded_only in [false, true] {
            let tmp = old_folder();
            let world = World::old(tmp.path());
            noted_by_the_old_helper(tmp.path());
            world.set(|is| {
                is.runs_from = runs_from;
                is.on_a_disk_image = on_a_disk_image;
                if loaded_only {
                    is.loaded = is.registration.take();
                }
            });
            let out = world.refused();
            assert!(out.detail.contains("Applications folder"), "{}", out.detail);
            assert_eq!(world.events(), ["start old"], "nothing was stopped");
            assert!(world.old_runs());
            if !loaded_only {
                assert_eq!(world.check().exit_code, 1);
            }
            // The user moved it.
            world.set(|is| {
                is.runs_from = None;
                is.on_a_disk_image = false;
            });
            world.done();
            assert_taken_over(&world, "from a lasting place");
        }
        // Without background earning there is nothing to register, and CashPilot opens.
        let tmp = old_folder();
        let world = World::new(tmp.path(), Computer::default());
        world.set(|is| {
            is.runs_from = runs_from;
            is.on_a_disk_image = on_a_disk_image;
        });
        world.done();
        assert_eq!(world.get(|is| is.registration.clone()), None);
    }
}
