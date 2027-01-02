//! The takeover from its first check to `Done`, for the window and the daemon.
//!
//! [`plan`] decides, and only reads. A current folder starts directly. Everything else goes
//! through [`take_over`]: check, fence, stop, copy, update, install, `Done`.

use super::Stop;
use super::failure::{Earning, Failure, Phase};
use super::guard::{self, Look};
use super::helpers::{OldHelper, may_end, none_came_back, old_helpers, stop_old_helpers};
use super::native_node::{self, LeftBehind, Node};
use super::preflight::{self, Preflight};
use super::start::{DataState, data_state};
use super::update::{Update, copy_and_update};
use super::{texts, work};
use crate::client_id::{ClientIdentity, device_hostname};
use crate::crypto::{write_private_atomic, write_private_atomic_report_published};
use crate::fault::reached;
use crate::helper::{RegistrationBinding, helper_args, read_helper_record_strict};
use crate::lock_wait::{LockDeadline, LockWaitError};
use crate::takeover::{
    CallerRole, FENCED_FROM_FILE, LoadedJob, ObservedProcessRole, ProcProbe,
    REPLACE_UNLOADED_JOB_FILE, REPLACEMENT_PENDING_DETAIL, RegistrationStatus, RewriteResult,
    TAKEOVER_LOCK_FILE, TAKEOVER_RUN_DIR, TakeoverContext, TakeoverOutcome, TakeoverRecord,
    TakeoverState, TargetFolderMatch, available_disk_space, is_program_of_ours,
    known_programs_of_ours, lock_file_still_linked, lost_lock_error, matches_any_target,
    old_program_paths, published_status, read_recorded_3x, read_takeover_record,
    record_self_process, registration_folder_match, registration_snapshot, replacement_helper_args,
    same_path, write_takeover_record,
};
use crate::task_read::Step;
use cashpilot_backup::{MigrateLock, PreUpgradeError};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// The pauses of a refused daemon between two attempts.
pub const DAEMON_REFUSAL_BACKOFF_SECS: &[u64] = &[30, 60, 120, 300];

/// Why a takeover stopped, and what was reached.
struct Halt {
    stop: Stop,
    phase: Phase,
    /// `None`: a look at the processes tells.
    earning: Option<Earning>,
    copy: Option<PathBuf>,
    published_copy: bool,
    stopped_pids: Vec<u32>,
    registration: RegistrationStatus,
}

impl From<Stop> for Halt {
    fn from(stop: Stop) -> Self {
        Self {
            stop,
            phase: Phase::BeforeChange,
            earning: None,
            copy: None,
            published_copy: false,
            stopped_pids: Vec::new(),
            registration: RegistrationStatus::Unchanged,
        }
    }
}

/// The account's one helper registration, seen from this folder.
struct Registration {
    exe: Option<String>,
    /// It starts this program, or one this version has run from.
    ours: bool,
    serves: TargetFolderMatch,
}

/// The folder a registration names for a program that does not know such an argument. Only
/// this version does: its programs are noted in the folder they serve.
fn ignored_folder(
    ctx: &TakeoverContext<'_>,
    exe: Option<&str>,
    ours: bool,
) -> Result<Option<String>, Stop> {
    let Some(exe) = exe.filter(|_| !ours) else {
        return Ok(None);
    };
    let args = ctx
        .registrar
        .registered_args()
        .map_err(|e| registration_unread(ctx, e))?
        .unwrap_or_default();
    let [_, flag, dir] = &args[..] else {
        return Ok(None);
    };
    if flag != "--data-dir" {
        return Ok(None);
    }
    let dir_of = Path::new(dir);
    let programs = known_programs_of_ours(dir_of).map_err(|e| program_list_unread(dir_of, e))?;
    let ours_there = matches_any_target(exe, &programs, ctx.os);
    Ok((!ours_there).then(|| dir.clone()))
}

impl Registration {
    fn read(ctx: &TakeoverContext<'_>) -> Result<Self, Stop> {
        let failed = |e: String| registration_unread(ctx, e);
        let exe = ctx.registrar.registered_exe().map_err(failed)?;
        let ours = match &exe {
            Some(exe) => is_program_of_ours(ctx.app_dir, exe, ctx.own_exe, ctx.os)
                .map_err(|e| program_list_unread(ctx.app_dir, e))?,
            None => false,
        };
        let serves = match ignored_folder(ctx, exe.as_deref(), ours)? {
            // It starts with this folder's or another one's name, and serves neither for sure.
            Some(dir) => TargetFolderMatch::Unknown(format!(
                "it names the folder {dir}, which an earlier version does not use"
            )),
            // What could not be read may be whole. Only one of this version blocks nothing.
            None => match registration_folder_match(ctx, exe.as_deref()) {
                Err(why) if ours => TargetFolderMatch::Unknown(why),
                read => read.map_err(failed)?,
            },
        };
        Ok(Self { exe, ours, serves })
    }

    fn is_of_this_folder(&self) -> bool {
        self.exe.is_some() && self.serves == TargetFolderMatch::ThisFolder
    }

    /// It starts a program of this version from another place than this one.
    fn is_another_copy(&self, ctx: &TakeoverContext<'_>) -> bool {
        self.ours
            && self
                .exe
                .as_deref()
                .is_some_and(|exe| !same_path(exe, ctx.own_exe, ctx.os))
    }

    /// `Err` when it cannot be told which folder an earlier version's registration serves.
    /// One that starts a program of this version refuses nothing: no old version comes back
    /// through it.
    fn must_be_clear(&self, ctx: &TakeoverContext<'_>) -> Result<(), Stop> {
        match (&self.exe, &self.serves) {
            (Some(exe), TargetFolderMatch::Unknown(why)) if !self.ours => Err(Stop::new(
                "registration_unknown",
                format!(
                    "background earning is set up to start {exe}, and it cannot be told for which data folder ({why})"
                ),
                texts::turn_background_earning_off(ctx.os),
            )),
            _ => Ok(()),
        }
    }

    /// The one answer of `--check`, the start and the takeover: may this version write its
    /// own registration over this one? One of another copy of this version stays, and so does
    /// one of this version that cannot be judged. One of an earlier version that cannot be
    /// judged refuses, because it would start that version again.
    fn may_be_replaced(&self, ctx: &TakeoverContext<'_>) -> Result<bool, Stop> {
        self.must_be_clear(ctx)?;
        if !self.is_of_this_folder() || self.is_another_copy(ctx) {
            return Ok(false);
        }
        match ctx.registrar.unknown_setting() {
            Ok(None) => Ok(true),
            _ if self.ours => Ok(false),
            Ok(Some(setting)) => Err(Stop::new(
                "registration_unknown",
                format!(
                    "the setup of background earning has a setting that this version does not know ({setting}), and a new setup would lose it"
                ),
                texts::setup_with_an_unknown_setting(&texts::turn_background_earning_off(ctx.os)),
            )),
            Err(e) => Err(registration_unread(ctx, e)),
        }
    }
}

/// What to tell the user when background earning starts another copy of this version. Every
/// program of this version notes its place in the folder, so a program that is not noted is
/// an earlier version's: that is an update, and the takeover does it. The steps replace a
/// program, so the setup must surely serve this folder. It only reads.
pub fn earning_note(ctx: &TakeoverContext<'_>) -> Option<String> {
    let _step = Step::open();
    let registration = Registration::read(ctx).ok()?;
    if !registration.is_of_this_folder() || !registration.is_another_copy(ctx) {
        return None;
    }
    let exe = registration.exe?;
    let is_there =
        !matches!(fs::symlink_metadata(&exe), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    Some(texts::earning_uses_another_copy(
        ctx.os,
        &exe,
        is_there,
        ctx.own_exe,
    ))
}

/// What the user should read once after this version took the data of an earlier one, whoever did
/// it: the background helper has nobody who reads it. [`news_are_read`] ends it.
pub fn news(app_dir: &Path) -> Option<String> {
    let record = read_takeover_record(app_dir).ok().flatten()?;
    (record.state == TakeoverState::Done && record.news).then(texts::what_comes_back_later)
}

pub fn news_are_read(app_dir: &Path) -> Result<(), String> {
    match read_takeover_record(app_dir)? {
        Some(rec) if rec.news => {
            write_takeover_record(app_dir, &TakeoverRecord { news: false, ..rec })
        }
        _ => Ok(()),
    }
}

/// Background earning may only be set up to start a program that stays where it is.
fn has_a_lasting_place(ctx: &TakeoverContext<'_>) -> Result<(), Stop> {
    if !crate::helper::is_temporary_place(ctx.os, ctx.own_exe)
        && !ctx.registrar.is_on_a_disk_image(ctx.own_exe)
    {
        return Ok(());
    }
    Err(Stop::new(
        "registration_failed",
        format!(
            "CashPilot Club runs from a place that it will not stay in ({}), and background earning could not start it from there later",
            ctx.own_exe
        ),
        texts::move_the_app(),
    ))
}

/// The registration may be whole, so the user keeps it. When the cause is another file, the
/// text names that one.
fn registration_unread(ctx: &TakeoverContext<'_>, cause: String) -> Stop {
    let other = ctx
        .registrar
        .registration_changed_by()
        .filter(|file| cause.contains(&file.display().to_string()));
    let next = match other {
        Some(file) => texts::registration_changed_by(&file),
        None => texts::registration_unreadable(ctx.os),
    };
    Stop::new("registration_failed", cause, next)
}

/// Which programs of this version ran on `folder` tells whose the registration is.
fn program_list_unread(folder: &Path, cause: String) -> Stop {
    let list = folder
        .join(TAKEOVER_RUN_DIR)
        .join(crate::takeover::PROCESSES_3X_FILE);
    Stop::new(
        "registration_failed",
        cause,
        texts::process_list_unreadable(&list),
    )
}

/// The registration is whole, and the new one has no place or was not accepted.
fn registration_not_written(ctx: &TakeoverContext<'_>, cause: String) -> Stop {
    Stop::new(
        "registration_failed",
        cause,
        texts::registration_not_written(ctx.os),
    )
}

/// What a start has to do.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub data: DataState,
    /// An earlier takeover passed the fence and did not finish.
    pub unfinished: bool,
    /// The program of an earlier version that background earning starts for this folder.
    pub old_registration: Option<String>,
    /// The program of an earlier version that launchd still has loaded for this folder. Its
    /// registration may be another one by now, or gone.
    pub loaded_job: Option<String>,
    pub helpers: Vec<OldHelper>,
    /// What the earlier version runs without Docker.
    pub nodes: Vec<Node>,
    /// Services without Docker that do not run, and that an earlier version may have changed since
    /// the last copy of their identity.
    pub identities: Vec<Node>,
}

impl Plan {
    /// Nothing of an earlier version is left to take over.
    pub fn is_direct(&self) -> bool {
        !matches!(self.data, DataState::NeedsUpdate(_))
            && !self.unfinished
            && self.old_registration.is_none()
            && self.loaded_job.is_none()
            && self.helpers.is_empty()
            && self.nodes.is_empty()
    }
}

/// Decide what this start has to do. It only reads, and it does not walk the folder, look at
/// the free room or touch a key.
pub fn plan(ctx: &TakeoverContext<'_>, found: &Look) -> Result<Plan, Stop> {
    let helpers = old_helpers(ctx)?;
    // Only now: the look at all the programs can take seconds.
    let _step = Step::open();
    let registration = Registration::read(ctx)?;
    let mut old_registration = None;
    if !registration.ours && registration.may_be_replaced(ctx)? {
        has_a_lasting_place(ctx)?;
        old_registration = registration.exe.clone();
    }
    let job = loaded_job(ctx)?;
    let mut plan = Plan {
        data: found.data.clone(),
        unfinished: found.unfinished,
        old_registration,
        loaded_job: None,
        helpers,
        nodes: Vec::new(),
        identities: Vec::new(),
    };
    if let Some(LoadedJob::Other {
        exe,
        serves: RegistrationBinding::ThisFolder,
    }) = &job
    {
        // Only a registration that this version may write can take its place.
        if registration.exe.is_some() && !registration.may_be_replaced(ctx)? {
            return Err(job_stays(format!(
                "launchd still has the background helper of an earlier version loaded for this folder ({exe}), and the setup of background earning is not this one's"
            )));
        }
        has_a_lasting_place(ctx)?;
        plan.loaded_job = Some(exe.clone());
    }
    // A folder of this version has its own services in the list. They are a node of the earlier
    // version again when that one was opened in between.
    let is_back = plan.unfinished
        || plan.old_registration.is_some()
        || plan.loaded_job.is_some()
        || !plan.helpers.is_empty();
    // It can also have left nothing but the node itself.
    let left = native_node::left_behind(ctx, &found.list)?;
    if found.earlier || is_back || left == LeftBehind::Runs {
        plan.nodes = found.nodes.clone()?;
        native_node::check(ctx, &plan.nodes)?;
    } else if left == LeftBehind::Stopped {
        // Nothing is stopped, so what is wrong with the service is no reason to refuse: who has
        // removed the identity must be able to open the app.
        plan.identities = found.nodes.clone().unwrap_or_default();
    }
    if !plan.is_direct() {
        job_makes_room(ctx, job.as_ref(), &registration)?;
    }
    Ok(plan)
}

/// What launchd has loaded. `Err` when it gives no answer, or when it cannot be told which
/// folder the job of an earlier version serves: that version could start again at any time.
fn loaded_job(ctx: &TakeoverContext<'_>) -> Result<Option<LoadedJob>, Stop> {
    let is_ours = |exe: &str| is_program_of_ours(ctx.app_dir, exe, ctx.own_exe, ctx.os);
    let job = ctx
        .registrar
        .loaded_job(ctx.own_exe, &is_ours)
        .map_err(job_stays)?;
    if let Some(LoadedJob::Other {
        exe,
        serves: RegistrationBinding::Unknown(why),
    }) = &job
    {
        return Err(Stop::new(
            "registration_unknown",
            format!(
                "launchd has a background helper loaded that starts {exe}, and it cannot be told for which data folder ({why})"
            ),
            texts::unload_the_job(),
        ));
    }
    Ok(job)
}

fn serves_another_folder(job: Option<&LoadedJob>) -> Option<&str> {
    match job {
        Some(LoadedJob::Other {
            serves: RegistrationBinding::AnotherFolder(dir),
            ..
        }) => Some(dir),
        _ => None,
    }
}

/// launchd has one job per account. The job of another folder is never unloaded, so this
/// folder's setup cannot be put in its place.
fn job_makes_room(
    ctx: &TakeoverContext<'_>,
    job: Option<&LoadedJob>,
    registration: &Registration,
) -> Result<(), Stop> {
    match serves_another_folder(job) {
        Some(dir) if registration.may_be_replaced(ctx)? => Err(job_stays(format!(
            "launchd has the background helper of another data folder loaded ({dir}), and it was left as it is"
        ))),
        _ => Ok(()),
    }
}

/// The user takes the job away. Nothing was changed.
fn job_stays(cause: String) -> Stop {
    Stop::new("registration_failed", cause, texts::unload_the_job())
}

/// The folders where the last try of this process did not come to its end. The record alone does
/// not tell: a folder can refuse to be written.
static NOT_THROUGH: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// The folder as it was named, and by its real path once it is there.
fn names_of(app_dir: &Path) -> impl Iterator<Item = PathBuf> {
    [Some(app_dir.to_owned()), fs::canonicalize(app_dir).ok()]
        .into_iter()
        .flatten()
}

/// Whether this process tries to take over `app_dir` right now, or was refused there last.
pub(super) fn is_not_through(app_dir: &Path) -> bool {
    let open = NOT_THROUGH.lock().unwrap_or_else(PoisonError::into_inner);
    names_of(app_dir).any(|name| open.contains(&name))
}

/// Take over the folder, or find that nothing has to be taken over.
pub fn run(ctx: &TakeoverContext<'_>) -> Result<TakeoverOutcome, String> {
    let open = || NOT_THROUGH.lock().unwrap_or_else(PoisonError::into_inner);
    open().extend(names_of(ctx.app_dir));
    let outcome = run_once(ctx)?;
    if outcome.state == TakeoverState::Done {
        let mut open = open();
        for name in names_of(ctx.app_dir) {
            open.remove(&name);
        }
    }
    Ok(outcome)
}

/// Whether a refusal is noted in the folder. This version has worked there before, so a record
/// says that it may start services, and that is not true any more. A folder of the earlier version
/// stays as it is, and so does one that is not safe to write in.
fn notes_a_refusal(app_dir: &Path) -> bool {
    check_folder(app_dir).is_ok()
        && marker_stop(app_dir).is_none()
        && read_takeover_record(app_dir)
            .is_ok_and(|record| record.as_ref().is_some_and(TakeoverRecord::is_ours))
}

fn run_once(ctx: &TakeoverContext<'_>) -> Result<TakeoverOutcome, String> {
    // It may fill the disk of the temporary folder, where the look can need room.
    crate::upgrade::remove_abandoned_staging();
    // Before the first write: a path in this folder may lead somewhere else, and an earlier
    // version that stays must find its folder as it was. In a folder of this version the refusal is
    // noted, and that needs the lock.
    let refused = guard::look(ctx.app_dir, ctx.env, ctx.vm_host).err();
    if let Some(stop) = &refused
        && !notes_a_refusal(ctx.app_dir)
    {
        return Ok(outcome_of(ctx, &stop.clone().into(), false));
    }
    remove_our_leftovers(ctx.app_dir);
    // Recorded before the wait, so no concurrent takeover takes this process for an old one.
    if let Err(stop) = record_self(ctx) {
        return Ok(outcome_of(ctx, &refused.unwrap_or(stop).into(), false));
    }
    fs::create_dir_all(ctx.app_dir)
        .map_err(|e| format!("failed to create {}: {e}", ctx.app_dir.display()))?;
    let lock_path = ctx.app_dir.join(TAKEOVER_LOCK_FILE);
    let lock_file = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("failed to open {TAKEOVER_LOCK_FILE}: {e}"))?;
    let deadline = LockDeadline::new(ctx.clock, ctx.lock_wait_timeout, ctx.poll_interval);

    let since = ctx.clock.now_ms();
    let mut refused_meanwhile = None;
    let taken = deadline.take(&lock_path.display().to_string(), &mut || {
        match lock_file.try_lock() {
            Ok(()) => return Ok(Some(())),
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(e)) => {
                return Err(format!("failed to acquire {TAKEOVER_LOCK_FILE}: {e}"));
            }
        }
        // The process that holds the lock has just refused: its answer is ours too.
        refused_meanwhile = read_takeover_record(ctx.app_dir)?.filter(|rec| {
            rec.state == TakeoverState::Refused && rec.at_ms.is_some_and(|ms| ms >= since)
        });
        match refused_meanwhile {
            Some(_) => Err(String::new()),
            None => Ok(None),
        }
    });
    if let Some(rec) = refused_meanwhile {
        return Ok(TakeoverOutcome {
            reason: rec.reason,
            detail: rec.detail,
            registration: rec.registration,
            ..TakeoverOutcome::refused()
        });
    }
    match taken {
        Ok(()) => {}
        Err(LockWaitError::Failed(why)) => return Err(why),
        Err(err @ LockWaitError::TimedOut { .. }) => {
            return Ok(outcome_of(
                ctx,
                &super::update::lock_stop(&err).into(),
                false,
            ));
        }
    }
    if !lock_file_still_linked(&lock_file, &lock_path)? {
        let _ = lock_file.unlock();
        return Err(lost_lock_error());
    }
    let outcome = run_locked(ctx, &deadline);
    let _ = lock_file.unlock();
    Ok(outcome)
}

/// What a killed takeover left may fill the disk, so it goes before the first write: even
/// the list of our processes needs room. Another takeover that runs now keeps its own. What
/// cannot be removed is reported by the checks that come later.
fn remove_our_leftovers(app_dir: &Path) {
    crate::upgrade::remove_abandoned_staging();
    let path = app_dir.join(TAKEOVER_LOCK_FILE);
    if let Ok(file) = crate::crypto::open_regular_lock_file(&path, false)
        && file.try_lock().is_ok()
    {
        if lock_file_still_linked(&file, &path).unwrap_or(false) {
            let _ = work::remove_abandoned(app_dir);
        }
        let _ = file.unlock();
    }
}

/// The first thing the window and the daemon do in a folder that passed its check: make room,
/// then note this process there. `reads_only` removes nothing.
pub fn enter_folder(app_dir: &Path, reads_only: bool) -> Result<(), String> {
    if !reads_only {
        remove_our_leftovers(app_dir);
    }
    crate::takeover::record_current_process_at_startup(app_dir)
}

/// Every path a takeover uses is a real file or folder. A missing data folder is fine.
pub(super) fn check_folder(app_dir: &Path) -> Result<(), Stop> {
    super::folder::check_data_folder(app_dir).map_err(|problem| {
        Stop::new(
            "unsafe_folder",
            format!("{} {}", problem.path.display(), problem.cause),
            problem.next,
        )
    })
}

fn record_self(ctx: &TakeoverContext<'_>) -> Result<(), Stop> {
    record_self_process(ctx).map_err(|err| {
        let list = ctx
            .app_dir
            .join(TAKEOVER_RUN_DIR)
            .join(crate::takeover::PROCESSES_3X_FILE);
        let next = if crate::takeover::is_record_lock_timeout(&err) {
            texts::data_is_busy()
        } else {
            texts::process_list_unreadable(&list)
        };
        Stop::new("old_helper_alive", err, next)
    })
}

/// The folder belongs to an unfinished erase or restore.
pub(super) fn marker_stop(app_dir: &Path) -> Option<Stop> {
    let erase = app_dir.join(crate::paths::ERASE_MARKER_FILE);
    if fs::symlink_metadata(&erase).is_ok() {
        return Some(Stop::new(
            "uninstall_in_progress",
            format!(
                "the removal of this data folder did not finish ({})",
                erase.display()
            ),
            texts::finish_the_uninstall(),
        ));
    }
    cashpilot_backup::check_no_restore_in_progress(app_dir)
        .err()
        .map(|e| {
            Stop::new(
                "restore_in_progress",
                e.to_string(),
                texts::finish_the_restore(),
            )
        })
}

fn run_locked(ctx: &TakeoverContext<'_>, deadline: &LockDeadline<'_>) -> TakeoverOutcome {
    // The holder of the lock before us may have been killed. The look can need room.
    if check_folder(ctx.app_dir).is_ok() {
        let _ = work::remove_abandoned(ctx.app_dir);
    }
    // The holder before us, or another program, may have changed anything here meanwhile.
    let found = match guard::look(ctx.app_dir, ctx.env, ctx.vm_host) {
        Ok(found) => found,
        Err(stop) if notes_a_refusal(ctx.app_dir) => {
            let record = read_takeover_record(ctx.app_dir).ok().flatten();
            return refuse(ctx, record.as_ref(), &stop.into());
        }
        Err(stop) => return outcome_of(ctx, &stop.into(), false),
    };
    let record = found.record.clone();
    let done = plan(ctx, &found)
        .map_err(|stop| Box::new(stop.into()))
        .and_then(|plan| {
            if plan.is_direct() {
                direct_start(ctx, deadline, record.as_ref(), &plan)
                    .map_err(|stop| Box::new(stop.into()))
            } else {
                take_over(ctx, deadline, record.as_ref(), &plan)
            }
        });
    done.unwrap_or_else(|halt| refuse(ctx, record.as_ref(), &halt))
}

/// Note the refusal in the folder, with what the last record says about it.
fn refuse(
    ctx: &TakeoverContext<'_>,
    record: Option<&TakeoverRecord>,
    halt: &Halt,
) -> TakeoverOutcome {
    let daemon_waits = match ctx.role {
        CallerRole::Daemon => halt.published_copy && ctx.published_last_time,
        CallerRole::Window => record.is_some_and(|rec| rec.daemon_waits),
    };
    let outcome = outcome_of(ctx, halt, daemon_waits);
    let saved = write_takeover_record(
        ctx.app_dir,
        &TakeoverRecord {
            reason: outcome.reason.clone(),
            detail: outcome.detail.clone(),
            client_id: record.and_then(|rec| rec.client_id.clone()),
            daemon_waits,
            ours: record.is_some_and(TakeoverRecord::is_ours),
            news: record.is_some_and(|rec| rec.news),
            undecryptable_rows: record.map_or(0, |rec| rec.undecryptable_rows),
            ..new_record(ctx, TakeoverState::Refused, outcome.registration)
        },
    );
    // What stopped the takeover is what the user must read, not this. This process knows of the
    // refusal all the same.
    if let Err(err) = saved {
        eprintln!("CashPilot Club Desktop: {err}");
    }
    outcome
}

fn new_record(
    ctx: &TakeoverContext<'_>,
    state: TakeoverState,
    registration: RegistrationStatus,
) -> TakeoverRecord {
    TakeoverRecord {
        state,
        reason: "ok".to_owned(),
        detail: String::new(),
        at: ctx.clock.now_rfc3339(),
        at_ms: Some(ctx.clock.now_ms()),
        registration,
        client_id: None,
        daemon_waits: false,
        undecryptable_rows: 0,
        ours: false,
        news: false,
    }
}

fn outcome_of(ctx: &TakeoverContext<'_>, halt: &Halt, daemon_waits: bool) -> TakeoverOutcome {
    // A daemon of this version that the window sees may be past its last try.
    let daemon_retries = ctx.role == CallerRole::Daemon && !daemon_waits;
    let earning = halt.earning.unwrap_or_else(|| match old_helpers(ctx) {
        Ok(found) if !found.is_empty() => Earning::OldVersionRuns,
        Ok(_) if ctx.role == CallerRole::Daemon || !our_daemon_runs(ctx) => Earning::Off,
        _ => Earning::Unknown,
    });
    TakeoverOutcome {
        reason: halt.stop.reason.to_owned(),
        detail: Failure {
            phase: halt.phase,
            earning,
            daemon_retries,
            cause: halt.stop.cause.clone(),
            next: halt.stop.next.clone(),
            copy: halt.copy.clone(),
            // Without a compared copy, the newest one is worth a word once this try went that far.
            older_copy: match halt.phase {
                Phase::OldVersionStopped | Phase::Updating => {
                    work::newest_checked_copy(ctx.app_dir)
                }
                Phase::BeforeChange | Phase::Stopping => None,
            },
        }
        .message(),
        registration: halt.registration,
        stopped_pids: halt.stopped_pids.clone(),
        published_copy: halt.published_copy,
        ..TakeoverOutcome::refused()
    }
}

/// A daemon of this version is alive on this folder.
fn our_daemon_runs(ctx: &TakeoverContext<'_>) -> bool {
    read_recorded_3x(ctx.app_dir).is_ok_and(|list| {
        list.iter().filter(|rec| rec.pid != ctx.own_pid).any(|rec| {
            matches!(ctx.processes.probe(rec.pid), ProcProbe::Alive(id)
                if id.start_time_ms == rec.start_time_ms && id.role == ObservedProcessRole::Daemon)
        })
    })
}

fn intent_path(app_dir: &Path) -> PathBuf {
    app_dir
        .join(TAKEOVER_RUN_DIR)
        .join(REPLACE_UNLOADED_JOB_FILE)
}

/// An earlier takeover unloaded a helper job and could not put ours in its place yet.
fn replacement_is_owed(ctx: &TakeoverContext<'_>) -> Result<bool, Stop> {
    let path = intent_path(ctx.app_dir);
    path.try_exists().map_err(|e| {
        Stop::new(
            "unsafe_folder",
            format!("cannot read {}: {e}", path.display()),
            texts::data_folder_unreadable(),
        )
    })
}

/// Start without a copy and without a change to old data.
fn direct_start(
    ctx: &TakeoverContext<'_>,
    deadline: &LockDeadline<'_>,
    record: Option<&TakeoverRecord>,
    plan: &Plan,
) -> Result<TakeoverOutcome, Stop> {
    if plan.data == DataState::Fresh {
        // First, so a settings file or a database that this version writes next is never
        // taken for the data of an earlier one.
        ClientIdentity::load_or_init_by(ctx.app_dir, None, None, deadline)
            .map_err(|e| super::update::lock_stop(&e))?;
    }
    native_node::keep_identities(ctx.app_dir, &plan.identities)?;
    let done = record.filter(|rec| rec.state == TakeoverState::Done);
    let mut rec = done.cloned().unwrap_or_else(|| TakeoverRecord {
        news: record.is_some_and(|rec| rec.news),
        undecryptable_rows: record.map_or(0, |rec| rec.undecryptable_rows),
        ..new_record(ctx, TakeoverState::Done, RegistrationStatus::Unchanged)
    });
    let (registration, settled) = keep_registration(ctx, deadline)?;
    if settled {
        rec.detail = rec
            .detail
            .split("; ")
            .filter(|part| *part != REPLACEMENT_PENDING_DETAIL)
            .collect::<Vec<_>>()
            .join("; ");
    }
    rec.client_id = current_id(ctx.app_dir);
    if done != Some(&rec) {
        write_done(ctx, &rec)?;
    }
    if settled {
        // After the record: until then the next start settles it again.
        let _ = fs::remove_file(intent_path(ctx.app_dir));
    }
    Ok(TakeoverOutcome {
        state: TakeoverState::Done,
        reason: rec.reason,
        detail: rec.detail,
        registration,
        undecryptable_rows: rec.undecryptable_rows,
        ..TakeoverOutcome::refused()
    })
}

fn current_id(app_dir: &Path) -> Option<String> {
    ClientIdentity::validate_existing(app_dir)
        .ok()
        .flatten()
        .map(|identity| identity.id)
}

fn write_done(ctx: &TakeoverContext<'_>, rec: &TakeoverRecord) -> Result<(), Stop> {
    write_takeover_record(ctx.app_dir, rec)
        .map_err(|e| Stop::new("migration_failed", e, texts::data_folder_not_written()))
}

/// Keep a registration of ours that serves this folder up to date, and install the one an
/// earlier takeover still owes. The flag says that nothing is owed any more.
fn keep_registration(
    ctx: &TakeoverContext<'_>,
    deadline: &LockDeadline<'_>,
) -> Result<(RegistrationStatus, bool), Stop> {
    let owed = replacement_is_owed(ctx)?;
    let starts_us = |exe: &Option<String>| {
        exe.as_deref()
            .is_some_and(|exe| same_path(exe, ctx.own_exe, ctx.os))
    };
    let unread = |e| registration_unread(ctx, e);
    let first = ctx.registrar.registered_exe().map_err(unread)?;
    if (!starts_us(&first) && !(owed && first.is_none())) || has_a_lasting_place(ctx).is_err() {
        return Ok((RegistrationStatus::Unchanged, false));
    }
    let _lock = lock_registration(ctx, deadline)?;
    let step = Step::open();
    let now = Registration::read(ctx)?;
    // What launchd has loaded may still be another job: then the replacement stays owed.
    let may_load = owed
        && ctx
            .registrar
            .check_loaded_job_for_replacement(ctx.own_exe)
            .is_ok();
    let args = if starts_us(&now.exe) {
        if !now.may_be_replaced(ctx)? {
            return Ok((RegistrationStatus::Unchanged, false));
        }
        replacement_helper_args(ctx).map_err(unread)?
    } else if now.exe.is_none() && may_load {
        helper_args(Some(ctx.app_dir))
    } else {
        return Ok((RegistrationStatus::Unchanged, false));
    };
    // The write looks at the task again.
    drop(step);
    let written = ctx
        .registrar
        .rewrite_in_place(ctx.own_exe, &args, may_load)
        .map_err(|e| registration_not_written(ctx, e))?;
    Ok((status_of(written), may_load))
}

fn status_of(written: RewriteResult) -> RegistrationStatus {
    match written {
        RewriteResult::Rewritten => RegistrationStatus::Rewritten,
        RewriteResult::Unchanged => RegistrationStatus::Unchanged,
    }
}

/// One registration serves the whole computer account, so another folder's takeover must
/// not change it between our look and our write.
fn lock_registration(
    ctx: &TakeoverContext<'_>,
    deadline: &LockDeadline<'_>,
) -> Result<crate::helper::RegistrationLock, Stop> {
    deadline
        .take("the setup of background earning", &mut || {
            ctx.registrar.try_lock_registration()
        })
        .map_err(|e| super::update::lock_stop(&e))
}

fn take_over(
    ctx: &TakeoverContext<'_>,
    deadline: &LockDeadline<'_>,
    record: Option<&TakeoverRecord>,
    plan: &Plan,
) -> Result<TakeoverOutcome, Box<Halt>> {
    let recorded_id = record.and_then(|rec| rec.client_id.as_deref());
    // An unfinished takeover may have changed the data already.
    let before = if plan.unfinished {
        Phase::Updating
    } else {
        Phase::BeforeChange
    };
    let early = |stop: Stop| Halt {
        phase: before,
        ..Halt::from(stop)
    };
    let _registration_lock = lock_registration(ctx, deadline).map_err(early)?;
    let free = |path: &Path| match &ctx.free_disk_bytes_override {
        Some(free) => free.clone(),
        None => available_disk_space(path),
    };

    // Everything that can fail and stay failed comes before the first stop.
    let registration = Registration::read(ctx).map_err(early)?;
    let ours_to_replace = registration.may_be_replaced(ctx).map_err(early)?;
    let owed = replacement_is_owed(ctx).map_err(early)?;
    let job = loaded_job(ctx).map_err(early)?;
    job_makes_room(ctx, job.as_ref(), &registration).map_err(early)?;
    let another_folders_job = serves_another_folder(job.as_ref()).is_some();
    let not_written = |e: String| registration_not_written(ctx, e);
    let unread = |e: String| registration_unread(ctx, e);
    let args = if ours_to_replace {
        replacement_helper_args(ctx).map_err(|e| early(unread(e)))?
    } else {
        // Nothing on disk says which folder: name the one the loaded job serves.
        helper_args(Some(ctx.app_dir))
    };
    let will_be_written = ours_to_replace
        || (registration.exe.is_none() && !another_folders_job && (owed || job.is_some()));
    if will_be_written {
        has_a_lasting_place(ctx).map_err(early)?;
        ctx.registrar
            .prepare_rewrite(ctx.own_exe, &args)
            .map_err(|e| early(not_written(e)))?;
    }
    if registration.exe.is_some() && !ours_to_replace {
        // It is another folder's, or it stays with a program of this version. What launchd
        // still has loaded may be an earlier version's of this folder all the same.
        let check = |exe: &str| ctx.registrar.check_loaded_job_leaves_this_folder(exe);
        let another_copy = registration.exe.as_deref().filter(|_| registration.ours);
        check(ctx.own_exe)
            .or_else(|why| another_copy.map_or(Err(why), check))
            .map_err(|e| early(job_stays(e)))?;
    }
    preflight::check(&Preflight {
        app_dir: ctx.app_dir,
        keychain: Some(ctx.keychain),
        free: &free,
        read_only: false,
    })
    .map_err(early)?;
    // Its file stays, so it is taken only once the checks have passed.
    let migrate_lock = deadline
        .take(
            &ctx.app_dir
                .join(cashpilot_backup::MIGRATE_LOCK_FILENAME)
                .display()
                .to_string(),
            &mut || match MigrateLock::try_acquire(ctx.app_dir) {
                Ok(lock) => Ok(Some(lock)),
                Err(PreUpgradeError::LockHeld) => Ok(None),
                Err(e) => Err(format!("cannot take .migrate.lock: {e}")),
            },
        )
        .map_err(|e| early(super::update::lock_stop(&e)))?;

    // The fence can end the helper on macOS, so the proof is read again right before it.
    let helpers = old_helpers(ctx).map_err(early)?;
    // The identity has its copy before anything is stopped, and nothing about it is in doubt.
    native_node::check(ctx, &plan.nodes).map_err(early)?;
    native_node::keep_identities(ctx.app_dir, &plan.nodes).map_err(early)?;
    native_node::keep_identities(ctx.app_dir, &plan.identities).map_err(early)?;
    write_fence_mark(ctx).map_err(early)?;
    let snapshot = registration_snapshot(ctx);
    let mut unloaded = owed;
    // What the service manager runs right now must be one of these helpers.
    let restarted = RefCell::new(None);
    let may_end = |pid: u32| {
        may_end(ctx, &helpers, pid).map_err(|stop| {
            let cause = stop.cause.clone();
            *restarted.borrow_mut() = Some(stop);
            cause
        })
    };
    let fence = if ours_to_replace {
        ctx.registrar
            .fence_launch_authority(ctx.own_exe, &args, &may_end)
            .map(|written| status_of(written) == RegistrationStatus::Rewritten)
    } else if another_folders_job {
        // It stays. Only what launchd has loaded now counts.
        ctx.registrar
            .check_loaded_job_leaves_this_folder(ctx.own_exe)
            .map(|()| false)
    } else if registration.exe.is_none() {
        // Written after the job is proven and before it is unloaded, and taken back when it
        // was not: a job that somebody else removes later is not set up again.
        let intent = intent_path(ctx.app_dir);
        let remove = || {
            fs::remove_file(&intent).map_err(|e| format!("cannot remove {}: {e}", intent.display()))
        };
        let note = |unloads: bool| match (owed, unloads) {
            // An earlier attempt left it, and it stays true.
            (true, _) => Ok(()),
            (false, false) => remove(),
            (false, true) => {
                write_private_atomic_report_published(&intent, b"").map_err(|(published, e)| {
                    let why = format!("cannot write {}: {e}", intent.display());
                    match published.then(remove) {
                        Some(Err(left)) => format!("{why}; {left}"),
                        _ => why,
                    }
                })
            }
        };
        ctx.registrar
            .fence_unregistered_launch_authority(ctx.own_exe, &may_end, &note)
            .map(|job| {
                unloaded |= job;
                false
            })
    } else {
        Ok(false)
    };
    let fenced = fence.and_then(|rewritten| {
        let now = Registration::read(ctx).map_err(|stop| stop.cause)?;
        if now.is_of_this_folder() && !now.ours {
            return Err(format!(
                "background earning is still set up to start {}",
                now.exe.unwrap_or_default()
            ));
        }
        reached("fenced", ctx.app_dir).map_err(|e| e.to_string())?;
        Ok(rewritten)
    });
    if let Some(stop) = restarted.take() {
        return Err(Box::new(early(stop)));
    }
    let rewritten = fenced.map_err(|why| Halt {
        phase: if plan.unfinished {
            Phase::Updating
        } else {
            Phase::Stopping
        },
        registration: published_status(ctx, &snapshot, RegistrationStatus::Unchanged),
        ..Halt::from(not_written(format!(
            "the old version could not be kept from starting again: {why}"
        )))
    })?;
    let fence_status = if rewritten {
        RegistrationStatus::Rewritten
    } else {
        RegistrationStatus::Unchanged
    };

    let stopped_pids = stop_old_helpers(ctx, &helpers).map_err(|(stop, stopped_pids)| Halt {
        phase: if plan.unfinished {
            Phase::Updating
        } else {
            Phase::Stopping
        },
        stopped_pids,
        registration: fence_status,
        ..Halt::from(stop)
    })?;
    // From here on nothing of the old version works on this folder.
    let had_old_version = !helpers.is_empty() || ours_to_replace || unloaded;
    let late = |stop: Stop| Halt {
        phase: match (plan.unfinished, had_old_version) {
            (true, _) => Phase::Updating,
            (false, true) => Phase::OldVersionStopped,
            (false, false) => Phase::BeforeChange,
        },
        earning: Some(earning_after_the_stop(ctx)),
        stopped_pids: stopped_pids.clone(),
        registration: fence_status,
        ..Halt::from(stop)
    };
    // Only an earlier version writes its registration again. So a registration that came back
    // says that one ran since the comparison, also when it has ended, and it may have changed
    // the data.
    let still_current = |copy: Option<PathBuf>| copy.filter(|_| nothing_came_back(ctx).is_ok());
    let disk =
        |e: std::io::Error| Stop::new("migration_failed", e.to_string(), texts::check_the_disk());
    reached("stopped", ctx.app_dir).map_err(|e| late(disk(e)))?;

    let mut undecryptable = 0;
    let mut published_copy = false;
    let mut data = None;
    let now = data_state(ctx.app_dir, ctx.env, recorded_id).map_err(late)?;
    if now == DataState::Fresh {
        // The old version is set up here, but it has never written anything.
        ClientIdentity::load_or_init_by(ctx.app_dir, None, None, deadline)
            .map_err(|e| late(super::update::lock_stop(&e)))?;
    } else {
        let updated = copy_and_update(&Update {
            app_dir: ctx.app_dir,
            env: ctx.env,
            lock: &migrate_lock,
            keychain: ctx.keychain,
            deadline,
            free: &free,
            legacy_hostname: ctx
                .legacy_hostname
                .map_or_else(device_hostname, str::to_owned),
            recorded_id: recorded_id.map(str::to_owned),
            source_version: read_helper_record_strict(ctx.app_dir)
                .ok()
                .flatten()
                .map(|rec| rec.version),
            time: ctx.clock.now_rfc3339(),
            before_change: &|| nothing_came_back(ctx),
        })
        .map_err(|not| {
            let halt = late(not.stop.clone());
            Halt {
                phase: if not.data_changed {
                    Phase::Updating
                } else {
                    halt.phase
                },
                copy: still_current(not.copy.as_ref().map(|copy| copy.path.clone())),
                published_copy: not.published,
                ..halt
            }
        })?;
        undecryptable = updated.undecryptable;
        published_copy = updated.published;
        data = Some(updated);
    }

    let last = |stop: Stop, registration| Halt {
        phase: Phase::Updating,
        copy: still_current(
            data.as_ref()
                .filter(|data| data.copy_is_current(ctx.app_dir))
                .map(|data| data.copy.path.clone()),
        ),
        published_copy,
        registration,
        ..late(stop)
    };
    // What came back may be gone again before the text is written, and its changes are not.
    let came_back = |stop: Stop, registration| Halt {
        copy: None,
        ..last(stop, registration)
    };
    // A registration that came back is reported, not written over.
    nothing_came_back(ctx).map_err(|stop| came_back(stop, fence_status))?;
    let snapshot = registration_snapshot(ctx);
    // What is owed stays owed while launchd has another folder's job.
    let may_install = unloaded && !another_folders_job;
    let (registration, installed) = install_registration(ctx, may_install).map_err(|e| {
        last(
            not_written(e),
            published_status(ctx, &snapshot, fence_status),
        )
    })?;
    let registration = if rewritten {
        RegistrationStatus::Rewritten
    } else {
        registration
    };
    reached("installed", ctx.app_dir).map_err(|e| last(disk(e), registration))?;
    nothing_came_back(ctx).map_err(|stop| came_back(stop, registration))?;
    // Last, so only `Done` can still fail once it has ended. This version starts it after that.
    native_node::stop(ctx, &plan.nodes).map_err(|stop| last(stop, registration))?;
    if !plan.nodes.is_empty() {
        // Its end can take seconds, enough to open the earlier version and to start another one.
        nothing_came_back(ctx).map_err(|stop| came_back(stop, registration))?;
        native_node::none_runs(ctx, &plan.nodes).map_err(|stop| last(stop, registration))?;
    }

    let mut notes = Vec::new();
    if undecryptable > 0 {
        notes.push(format!(
            "{undecryptable} saved value(s) cannot be opened with the key of this computer account; they were kept as they are"
        ));
    }
    let still_owed = unloaded && !installed;
    if still_owed {
        notes.push(REPLACEMENT_PENDING_DETAIL.to_owned());
    }
    let rec = TakeoverRecord {
        detail: notes.join("; "),
        client_id: current_id(ctx.app_dir),
        undecryptable_rows: undecryptable,
        news: record.map_or(data.is_some(), |rec| {
            rec.news || (data.is_some() && !rec.is_ours())
        }),
        ..new_record(ctx, TakeoverState::Done, registration)
    };
    write_done(ctx, &rec).map_err(|stop| last(stop, registration))?;
    if !still_owed {
        let _ = fs::remove_file(intent_path(ctx.app_dir));
    }
    // While this file is there, the next start takes over again. That is safe.
    let _ = fs::remove_file(ctx.app_dir.join(TAKEOVER_RUN_DIR).join(FENCED_FROM_FILE));
    Ok(TakeoverOutcome {
        state: TakeoverState::Done,
        reason: rec.reason,
        detail: rec.detail,
        registration,
        migrated: true,
        stopped_pids,
        undecryptable_rows: undecryptable,
        published_copy,
    })
}

/// The old version may have been opened again since its stop. Its processes and the
/// registration are read again before the first change of the data and before `Done`.
fn nothing_came_back(ctx: &TakeoverContext<'_>) -> Result<(), Stop> {
    none_came_back(ctx)?;
    let registration = Registration::read(ctx)?;
    if registration.ours {
        return Ok(());
    }
    registration.must_be_clear(ctx)?;
    match registration.exe {
        Some(exe) if registration.serves == TargetFolderMatch::ThisFolder => Err(Stop::new(
            "registration_failed",
            format!("background earning is set up to start {exe} again"),
            texts::quit_the_old_window(ctx.os),
        )),
        _ => Ok(()),
    }
}

/// What earns after the stop: nothing, unless the old version came back.
fn earning_after_the_stop(ctx: &TakeoverContext<'_>) -> Earning {
    match old_helpers(ctx) {
        Ok(found) if found.is_empty() => Earning::Off,
        Ok(_) => Earning::OldVersionRuns,
        Err(_) => Earning::Unknown,
    }
}

/// Note the old programs before the fence hides them. The file also says that a takeover is
/// not finished, so it is written when there is none, too.
fn write_fence_mark(ctx: &TakeoverContext<'_>) -> Result<(), Stop> {
    let failed = |e: String| {
        Stop::new(
            "backup_failed",
            format!("cannot note the old version: {e}"),
            texts::data_folder_not_written(),
        )
    };
    let mut programs = old_program_paths(ctx)?;
    programs.retain(|exe| !same_path(exe, ctx.own_exe, ctx.os));
    programs.sort();
    programs.dedup();
    let folder = ctx.app_dir.join(TAKEOVER_RUN_DIR);
    fs::create_dir_all(&folder).map_err(|e| failed(e.to_string()))?;
    let bytes = serde_json::to_vec(&programs).map_err(|e| failed(e.to_string()))?;
    write_private_atomic(&folder.join(FENCED_FROM_FILE), &bytes).map_err(|e| failed(e.to_string()))
}

/// Set up background earning with this program where the old version had it. `false`: there
/// is none to set up, or another folder has it.
fn install_registration(
    ctx: &TakeoverContext<'_>,
    unloaded: bool,
) -> Result<(RegistrationStatus, bool), String> {
    let now = Registration::read(ctx).map_err(|stop| stop.cause)?;
    let args = if now.may_be_replaced(ctx).map_err(|stop| stop.cause)? {
        replacement_helper_args(ctx)?
    } else if now.exe.is_none() && unloaded {
        // Nothing on disk says which folder: name the one the unloaded job served.
        helper_args(Some(ctx.app_dir))
    } else {
        return Ok((RegistrationStatus::Unchanged, false));
    };
    let written = ctx.registrar.rewrite_in_place(ctx.own_exe, &args, true)?;
    Ok((status_of(written), true))
}

/// Run the daemon's takeover until it is done. A refused daemon never exits: the service
/// manager would start it again at once. After two attempts in a row that each published
/// another copy and still failed, it stops copying and waits until `finished` says that the
/// user has completed the takeover in the window.
///
/// `attempt` gets whether the last attempt published a copy. `max_attempts` is for tests.
pub fn run_daemon_with_backoff(
    mut attempt: impl FnMut(bool) -> Result<TakeoverOutcome, String>,
    mut finished: impl FnMut() -> bool,
    mut sleep: impl FnMut(Duration),
    max_attempts: Option<usize>,
) -> Result<(), String> {
    let mut refusals = 0usize;
    let mut copies = 0;
    loop {
        if copies < 2 || finished() {
            let why = match attempt(copies == 1) {
                Ok(out) if out.state == TakeoverState::Done => return Ok(()),
                Ok(out) => {
                    copies = if out.published_copy { copies + 1 } else { 0 };
                    format!("{}: {}", out.reason, out.detail)
                }
                Err(err) => err,
            };
            if max_attempts.is_some_and(|limit| refusals + 1 >= limit) {
                return Err(why);
            }
        }
        let pause =
            DAEMON_REFUSAL_BACKOFF_SECS[refusals.min(DAEMON_REFUSAL_BACKOFF_SECS.len() - 1)];
        refusals += 1;
        sleep(Duration::from_secs(pause));
    }
}

/// Whether a takeover of this folder ended in `Done` at `since_ms` or later. An older record
/// says nothing: a refusal that could not be written leaves it in place.
pub fn is_done_since(app_dir: &Path, since_ms: u64) -> bool {
    matches!(read_takeover_record(app_dir), Ok(Some(rec))
        if rec.state == TakeoverState::Done && rec.at_ms.is_some_and(|at| at >= since_ms))
}
