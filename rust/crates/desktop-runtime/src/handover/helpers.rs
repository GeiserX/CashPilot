//! Which old programs still work on this data folder?
//!
//! One answer for every path: the first start, a start after `Done`, the stop, and the look
//! after it. A process is stopped only when its program, its data folder, its process ID and
//! its start time were read from that process itself. A record in the folder is no proof: it
//! is copied along with the folder, and then it names a process that serves the original.
//! What cannot be read makes the takeover refuse. It never leads to a weaker proof.

use super::Stop;
use super::old_vm::{self, GuardState};
use super::texts;
use crate::helper::read_helper_record_strict;
use crate::paths::TargetOs;
use crate::process_probe::{LINUX_NAME_BYTES, MACOS_NAME_BYTES, strip_linux_deleted_suffix};
use crate::takeover::{
    FolderComparison, FolderSeen, ObservedProcessRole, ProcIdentity, ProcProbe, ProcessTable,
    RecordedProcess, StopSignal, TakeoverContext, compare_folders, is_recorded_3x,
    is_unclassifiable_deleted_exe, known_programs_of_ours, look_at_folder, matches_any_target,
    old_program_paths, path_basename, read_recorded_3x,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const REASON: &str = "old_helper_alive";

/// How far two readings of one start time can lie apart: both add the clock ticks since the
/// boot to a boot time that is rounded to a second.
const SAME_START_MS: u64 = 2_000;

/// How long a program of ours may take from its start to its own note, and an earlier version
/// that opened this one to its end.
const NOTES_ITSELF: Duration = Duration::from_secs(2);

/// What one live process means for this folder.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Answer {
    /// Not an old CashPilot Desktop, or one of another folder: left alone.
    LeaveAlone,
    /// An old background helper of this folder.
    ServesThisFolder(OldHelper),
    /// It may be one. Nothing is stopped.
    Refuse(Stop),
}

/// An old background helper, with all four parts of the proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldHelper {
    pub pid: u32,
    pub process: ProcIdentity,
    /// What the scan that found it went by. Later looks use the same.
    known: Arc<Known>,
}

/// What says which programs to look for, read before a scan. The path of a process that a scan
/// finds never joins it.
#[derive(Debug, PartialEq, Eq)]
struct Known {
    /// The programs of the registration, the old record and an unfinished takeover, also by
    /// the place a link among them leads to.
    paths: Vec<String>,
    /// Where this version or a later one has run on this folder, this program included.
    ours: Vec<String>,
    /// Process ID and start time of the old helper that noted itself last. They find it also
    /// when its program was renamed or hides its path. They never prove its folder or program.
    noted: Option<(u32, i64)>,
}

impl Known {
    fn read(ctx: &TakeoverContext<'_>) -> Result<Self, Stop> {
        let mut paths = old_program_paths(ctx)?;
        let real: Vec<String> = paths
            .iter()
            .filter_map(|path| std::fs::canonicalize(path).ok())
            .map(|path| path.display().to_string())
            .collect();
        paths.extend(real);
        let mut ours = known_programs_of_ours(ctx.app_dir).map_err(|e| list_stop(ctx, e))?;
        ours.push(ctx.own_exe.to_owned());
        Ok(Self {
            paths,
            ours,
            noted: read_helper_record_strict(ctx.app_dir)
                .ok()
                .flatten()
                .map(|rec| (rec.pid, rec.started)),
        })
    }

    /// The image of a process is one that a record of CashPilot Desktop names by its path. A
    /// name alone is no proof: anybody's program can have it.
    fn accepts(&self, os: TargetOs, exe: &str) -> bool {
        matches_any_target(exe, &self.paths, os) || matches_any_target(exe, &self.ours, os)
    }

    /// The image is the one this version noted itself with. An update may have deleted the
    /// file, so that the system names none, or moved it to another folder.
    fn is_image_of_ours(&self, os: TargetOs, exe: Option<&str>) -> bool {
        exe.is_none_or(|exe| {
            let name = path_basename(strip_linux_deleted_suffix(exe).0);
            matches_any_target(exe, &self.ours, os)
                || self.ours.iter().any(|ours| path_basename(ours) == name)
        })
    }
}

/// The list of our own processes cannot be read. It only notes what runs.
fn list_stop(ctx: &TakeoverContext<'_>, why: String) -> Stop {
    let list = ctx
        .app_dir
        .join(crate::takeover::TAKEOVER_RUN_DIR)
        .join(crate::takeover::PROCESSES_3X_FILE);
    Stop::new(REASON, why, texts::process_list_unreadable(&list))
}

/// Every live old helper of this folder. `Err` when one process cannot be judged, or an old
/// window of this folder is open.
pub fn old_helpers(ctx: &TakeoverContext<'_>) -> Result<Vec<OldHelper>, Stop> {
    let known = Arc::new(Known::read(ctx)?);
    let mut found = Vec::new();
    for pid in ctx.processes.list_pids().map_err(|e| {
        Stop::new(
            REASON,
            format!("cannot list the running programs: {e}"),
            texts::unidentified_process(),
        )
    })? {
        match judge_once_noted(ctx, &known, pid)? {
            Answer::LeaveAlone => {}
            Answer::ServesThisFolder(helper) => found.push(helper),
            Answer::Refuse(stop) => return Err(stop),
        }
    }
    Ok(found)
}

/// [`judge`]. A program that was just started from our own file gets a moment to note itself,
/// and what started this program a moment to end.
fn judge_once_noted(
    ctx: &TakeoverContext<'_>,
    known: &Arc<Known>,
    pid: u32,
) -> Result<Answer, Stop> {
    let poll = ctx.poll_interval.max(Duration::from_millis(1));
    let mut looks_left = NOTES_ITSELF.as_millis() / poll.as_millis();
    loop {
        let noted = read_recorded_3x(ctx.app_dir).map_err(|e| list_stop(ctx, e))?;
        let probe = ctx.processes.probe(pid);
        let is_new = matches!(&probe, ProcProbe::Alive(id)
            if id.start_time_ms.saturating_add_unsigned(SAME_START_MS) >= ctx.own_start_time_ms
                && matches_any_target(&id.exe_path, &known.ours, ctx.os));
        let answer = judge(ctx, known, &noted, pid, probe);
        if !(is_new || ctx.parent_pid == Some(pid))
            || answer == Answer::LeaveAlone
            || looks_left == 0
        {
            return Ok(answer);
        }
        looks_left -= 1;
        ctx.clock.sleep(poll);
    }
}

fn judge(
    ctx: &TakeoverContext<'_>,
    known: &Arc<Known>,
    recorded: &[RecordedProcess],
    pid: u32,
    probe: ProcProbe,
) -> Answer {
    if pid == ctx.own_pid {
        return Answer::LeaveAlone;
    }
    let (exe, start, id, why) = match probe {
        ProcProbe::Gone => return Answer::LeaveAlone,
        ProcProbe::Alive(id) => (
            Some(id.exe_path.clone()),
            Some(id.start_time_ms),
            Some(id),
            String::new(),
        ),
        ProcProbe::Unreadable {
            exe_path,
            start_time_ms,
            reason,
        } => (exe_path, start_time_ms, None, reason),
    };
    let start = start.filter(|ms| *ms > 0);
    let exe = exe.filter(|path| !path.trim().is_empty());

    if id.is_none() && ctx.processes.is_of_another_account(pid) {
        // It is not this account's to use this folder, and not ours to look into.
        return Answer::LeaveAlone;
    }
    let other_name = if id.is_none() {
        ctx.processes.called_as(pid)
    } else {
        None
    };
    // Ours, by its own note: process ID, exact start time and image. The kernel of macOS
    // names the image also when the program was started through a link.
    if let Some(start) = start
        && is_recorded_3x(recorded, pid, start)
        && (known.is_image_of_ours(ctx.os, exe.as_deref())
            || (ctx.os == TargetOs::MacOs
                && other_name.is_some()
                && known.is_image_of_ours(ctx.os, other_name.as_deref())))
    {
        return Answer::LeaveAlone;
    }
    let Some(exe) = exe else {
        // Nothing says that this is CashPilot, so nothing tells the user to end it.
        return Answer::Refuse(Stop::new(
            REASON,
            format!("the program of process {pid} cannot be read ({why})"),
            texts::unidentified_process(),
        ));
    };
    if ctx.os == TargetOs::Windows
        && let Some(answer) = judge_guard(ctx, pid, &exe)
    {
        return answer;
    }
    let noted = known
        .noted
        .zip(start)
        .is_some_and(|((noted, at), start)| noted == pid && at.abs_diff(start) <= SAME_START_MS);
    let called = |name: &str| {
        known.accepts(ctx.os, name)
            || is_desktop_name(ctx.os, name)
            || is_name_of(ctx.os, &known.paths, name)
    };
    if !noted
        && !called(&exe)
        && !is_unclassifiable_deleted_exe(&exe, ctx.os)
        && !other_name.as_deref().is_some_and(called)
    {
        return Answer::LeaveAlone;
    }

    let is_window = id
        .as_ref()
        .is_some_and(|id| id.role == ObservedProcessRole::Window);
    let refuse = |why: String| {
        Answer::Refuse(Stop::new(
            REASON,
            format!("{exe} (process {pid}) still runs, and {why}"),
            // A window ends when it is closed. The helper beside it can be another folder's.
            if is_window {
                texts::quit_the_old_window(ctx.os)
            } else {
                how_to_end(ctx.os)
            },
        ))
    };
    let Some(mut id) = id else {
        return Answer::Refuse(Stop::new(
            REASON,
            format!("{exe} (process {pid}) still runs, and what it does cannot be read ({why})"),
            texts::hidden_program(&how_to_end(ctx.os)),
        ));
    };
    if start.is_none() {
        return refuse("its start time cannot be read".to_owned());
    }
    // Windows gives the environment only to a second question. It goes to no other program than
    // one that is judged here. A drive letter can be another share in another sign-in of the same
    // account, so the names in there count only when the program belongs to our sign-in.
    if !id.env_known
        && id.argv_known
        && id.data_dir.is_none()
        && is_of_our_sign_in(ctx, pid, id.start_time_ms)
        && let Some(vars) = ctx.processes.folder_env(pid, id.start_time_ms)
    {
        (id.env_known, id.env_vars) = (true, vars);
    }
    match folder_of(ctx.os, pid, &id) {
        Err(why) => return refuse(why),
        // A program that runs has its folder. On Windows a drive can be there only for the
        // session of that program, and then nothing here says which folder it is.
        Ok(folder)
            if ctx.os == TargetOs::Windows
                && !matches!(look_at_folder(&folder), FolderSeen::Is(_)) =>
        {
            return refuse(format!(
                "its data folder {} cannot be found from here",
                folder.display()
            ));
        }
        Ok(folder) => match compare_folders(&folder, ctx.app_dir, ctx.os) {
            FolderComparison::Different => return Answer::LeaveAlone,
            FolderComparison::Indeterminate(why) => {
                return refuse(format!("its data folder cannot be compared ({why})"));
            }
            FolderComparison::Same => {}
        },
    }
    let proven = known.accepts(ctx.os, &exe);
    if !proven && !is_desktop_name(ctx.os, &exe) {
        return Answer::Refuse(Stop::new(
            REASON,
            format!("process {pid} runs {exe}, and nothing says that this is CashPilotClub"),
            texts::unidentified_process(),
        ));
    }
    match id.role {
        ObservedProcessRole::Daemon if !proven => {
            refuse("only its name says that it is CashPilotClub".to_owned())
        }
        // Every helper of an earlier version that has our program's place has noted itself.
        ObservedProcessRole::Daemon if !noted && matches_any_target(&exe, &known.ours, ctx.os) => {
            Answer::Refuse(Stop::new(
                REASON,
                format!(
                    "a background helper runs from {exe} (process {pid}), and nothing says of which version it is"
                ),
                texts::helper_without_a_note(&how_to_end(ctx.os)),
            ))
        }
        ObservedProcessRole::Daemon => Answer::ServesThisFolder(OldHelper {
            pid,
            process: id,
            known: Arc::clone(known),
        }),
        ObservedProcessRole::Window => Answer::Refuse(Stop::new(
            REASON,
            format!("a CashPilotClub window of an earlier version is open ({exe}, process {pid})"),
            texts::quit_the_old_window(ctx.os),
        )),
        ObservedProcessRole::Other => Answer::Refuse(Stop::new(
            REASON,
            format!("another CashPilotClub program works on this folder ({exe}, process {pid})"),
            texts::wait_for_the_other_program(),
        )),
        ObservedProcessRole::Unknown => refuse("its arguments cannot be read".to_owned()),
    }
}

/// `false` also when one of the two sign-ins is not known.
fn is_of_our_sign_in(ctx: &TakeoverContext<'_>, pid: u32, start_time_ms: i64) -> bool {
    let ours = ctx.processes.own_sign_in();
    let its = ctx.processes.sign_in_of(pid, start_time_ms);
    if ours.is_none() || its != ours {
        crate::trace::note(format!("sign-in: ours {ours:x?}, its {its:x?}"));
    }
    ours.is_some() && its == ours
}

/// The guard of the old Secure VM is no helper: it does not know this folder. It is told by
/// its exact place. A normal account cannot read the path of a SYSTEM process, only the
/// file name. Then the guard's folder and task on this computer decide, and what cannot be
/// read counts for the guard: an old helper never has this name, so nothing of this folder
/// is at risk, and our own guard would otherwise block every start.
fn judge_guard(ctx: &TakeoverContext<'_>, pid: u32, exe: &str) -> Option<Answer> {
    if !old_vm::is_guard_name(path_basename(exe)) {
        return None;
    }
    let state = if exe.contains(['\\', '/']) {
        old_vm::guard_at(exe).map_or(GuardState::Absent, |(folder, task)| {
            old_vm::guard_state_of(ctx.vm_host, &folder, &task)
        })
    } else {
        old_vm::guard_state(ctx.vm_host)
    };
    Some(match state {
        GuardState::Present | GuardState::Unknown(_) => Answer::LeaveAlone,
        GuardState::Absent => Answer::Refuse(Stop::new(
            REASON,
            format!(
                "{exe} (process {pid}) has the name of the Secure VM's guard, but this computer has no such guard at its place"
            ),
            texts::unidentified_process(),
        )),
    })
}

/// Exactly a name that a release gave its program, or what the kernel leaves of it.
fn is_desktop_name(os: TargetOs, exe: &str) -> bool {
    const NAME: &str = "cashpilot-desktop";
    let name = path_basename(strip_linux_deleted_suffix(exe).0).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let name = without_copy_number(name).replace(' ', "-");
    let is_cut = os == TargetOs::MacOs && !exe.contains('/') && exe.len() == MACOS_NAME_BYTES;
    let is_platform = |rest: &str| {
        rest.split_once('-').is_some_and(|(system, chip)| {
            ["darwin", "macos", "linux", "windows"].contains(&system)
                && ["amd64", "arm64", "universal"]
                    .iter()
                    .any(|whole| *whole == chip || (is_cut && whole.starts_with(chip)))
        })
    };
    name == NAME
        || name
            .strip_prefix(NAME)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(is_platform)
        || (os == TargetOs::Linux && !exe.contains('/') && name == NAME[..LINUX_NAME_BYTES])
}

/// `name (1)` and `name(1)` are how browsers save a file whose name is taken.
fn without_copy_number(name: &str) -> &str {
    name.strip_suffix(')')
        .and_then(|name| name.rsplit_once('('))
        .filter(|(_, number)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .map_or(name, |(name, _)| name.strip_suffix(' ').unwrap_or(name))
}

/// A process that is not ours to read has only a file name. Is it the name of one of `paths`?
/// On Linux and macOS it may be cut.
pub(super) fn is_name_of(os: TargetOs, paths: &[String], exe: &str) -> bool {
    let kept = match os {
        TargetOs::Linux => LINUX_NAME_BYTES,
        TargetOs::MacOs => MACOS_NAME_BYTES,
        TargetOs::Windows => usize::MAX,
    };
    let is_name = |path: &String| {
        let name = path_basename(path);
        name.eq_ignore_ascii_case(exe)
            || name
                .as_bytes()
                .get(..kept)
                .is_some_and(|cut| String::from_utf8_lossy(cut).eq_ignore_ascii_case(exe))
    };
    !exe.contains(['\\', '/']) && paths.iter().any(is_name)
}

/// What the user reads when another account of this computer runs CashPilot. It does not
/// block: that account has its own folder unless somebody has set up something else, and
/// which one it uses cannot be read. What such a program writes during an update is still
/// seen, because the update compares the data with the copy.
pub fn note_on_other_accounts(
    processes: &dyn ProcessTable,
    os: TargetOs,
    app_dir: &Path,
) -> Option<String> {
    let recorded: Vec<String> = read_helper_record_strict(app_dir)
        .ok()
        .flatten()
        .map(|rec| rec.exe)
        .into_iter()
        .collect();
    let programs: Vec<String> = processes
        .of_other_accounts(&|exe| {
            is_desktop_name(os, exe)
                || matches_any_target(exe, &recorded, os)
                || is_name_of(os, &recorded, exe)
        })
        .into_iter()
        .map(|(pid, exe)| format!("{exe} (process {pid})"))
        .collect();
    (!programs.is_empty()).then(|| texts::other_account_runs_it(&programs.join(", "), app_dir))
}

/// The data folder a process uses: its own arguments, or its own environment. Nothing else.
///
/// Only this version knows a folder argument. An earlier one ignores it and uses its
/// environment, so the argument counts only for a process that has noted itself, by ID and
/// start time, in the folder it names.
fn folder_of(os: TargetOs, pid: u32, id: &ProcIdentity) -> Result<PathBuf, String> {
    if !id.argv_known {
        return Err("its arguments cannot be read".to_owned());
    }
    if let Some(dir) = id.data_dir.as_deref() {
        if !crate::paths::is_absolute_for(os, dir) {
            return Err(format!("its data folder is a relative path ({dir})"));
        }
        let knows_it = read_recorded_3x(Path::new(dir))
            .is_ok_and(|list| is_recorded_3x(&list, pid, id.start_time_ms));
        return if knows_it {
            Ok(PathBuf::from(dir))
        } else {
            Err(format!(
                "it was started with a data folder ({dir}) that an earlier version does not use"
            ))
        };
    }
    if !id.env_known {
        return Err("which data folder it uses cannot be read".to_owned());
    }
    crate::paths::helper_env_app_dir_for(os, &id.env_vars)
        .map_err(|e| format!("its environment does not name one data folder ({e})"))
}

/// Stop the old helpers. Each one is judged again right before its stop, and all of them
/// before the first stop. Returns the stopped process IDs, also on an error. The end is a
/// new look at every process: no old helper of this folder may be left.
pub fn stop_old_helpers(
    ctx: &TakeoverContext<'_>,
    helpers: &[OldHelper],
) -> Result<Vec<u32>, (Stop, Vec<u32>)> {
    let mut stopped = Vec::new();
    for helper in helpers {
        still_the_same(ctx, helper).map_err(|stop| {
            crate::trace::note(format!(
                "FINAL stop_old_helpers/check before the first stop: {}",
                stop.cause
            ));
            (stop, Vec::new())
        })?;
    }
    for helper in helpers {
        match stop_one(ctx, helper) {
            Ok(true) => stopped.push(helper.pid),
            Ok(false) => crate::trace::note("stop_one: Ok(false), it ended by itself"),
            Err(stop) => {
                crate::trace::note(format!("FINAL stop_old_helpers/stop_one: {}", stop.cause));
                return Err((stop, stopped));
            }
        }
    }
    match none_came_back(ctx) {
        Ok(()) => {
            crate::trace::note(format!("FINAL stop_old_helpers: Ok({stopped:?})"));
            Ok(stopped)
        }
        Err(stop) => {
            crate::trace::note(format!(
                "FINAL stop_old_helpers/none_came_back: {}",
                stop.cause
            ));
            Err((stop, stopped))
        }
    }
}

/// Whether the service manager may end the process `pid` that it runs for its job right now:
/// only when it is one of `helpers`, read again at this moment.
pub fn may_end(ctx: &TakeoverContext<'_>, helpers: &[OldHelper], pid: u32) -> Result<(), Stop> {
    let same = match helpers.iter().find(|helper| helper.pid == pid) {
        Some(helper) => still_the_same(ctx, helper)?,
        None => false,
    };
    if same {
        return Ok(());
    }
    Err(Stop::new(
        REASON,
        format!(
            "the system has started the background helper again since CashPilotClub looked (process {pid}), and nothing was stopped"
        ),
        texts::helper_restarted(&how_to_end(ctx.os)),
    ))
}

/// Nothing of the old version may work on this folder now. For the looks after the stop.
pub fn none_came_back(ctx: &TakeoverContext<'_>) -> Result<(), Stop> {
    match old_helpers(ctx)?.first() {
        None => Ok(()),
        Some(back) => Err(runs_again(ctx, back)),
    }
}

fn runs_again(ctx: &TakeoverContext<'_>, helper: &OldHelper) -> Stop {
    Stop::new(
        REASON,
        format!(
            "the background helper of an earlier version runs again ({}, process {})",
            helper.process.exe_path, helper.pid
        ),
        how_to_end(ctx.os),
    )
}

/// `true`: this is still the process that was judged, and all four parts are read again.
/// `false`: it has ended. `Err`: something of it cannot be read now, or changed.
fn still_the_same(ctx: &TakeoverContext<'_>, helper: &OldHelper) -> Result<bool, Stop> {
    let probe = ctx.processes.probe_alone(helper.pid);
    match &probe {
        ProcProbe::Gone => {
            crate::trace::note("still_the_same: Gone");
            return Ok(false);
        }
        ProcProbe::Alive(now)
            if now.start_time_ms > 0 && now.start_time_ms != helper.process.start_time_ms =>
        {
            crate::trace::note(format!(
                "still_the_same: START TIME DIFFERS: {} then {}",
                helper.process.start_time_ms, now.start_time_ms
            ));
            // The ID belongs to another process now. The look at the end judges that.
            return Ok(false);
        }
        _ => {}
    }
    let seen = match &probe {
        ProcProbe::Alive(now) => format!(
            "start {} then {}, program {}, arguments {}, role {}",
            helper.process.start_time_ms,
            now.start_time_ms,
            same_or(&helper.process.exe_path, &now.exe_path),
            same_or(
                &(helper.process.argv_known, &helper.process.data_dir),
                &(now.argv_known, &now.data_dir)
            ),
            same_or(&helper.process.role, &now.role),
        ),
        other => format!("{other:?}"),
    };
    let recorded = read_recorded_3x(ctx.app_dir).map_err(|e| list_stop(ctx, e))?;
    let answer = judge(ctx, &helper.known, &recorded, helper.pid, probe);
    let (step, environment) = match &answer {
        Answer::ServesThisFolder(now) if now == helper => ("the same", "same".to_owned()),
        Answer::ServesThisFolder(now) => (
            "NO LONGER WHAT IT WAS",
            // Names and places of folders only.
            same_or(&helper.process.env_vars, &now.process.env_vars),
        ),
        Answer::LeaveAlone => ("NO LONGER WHAT IT WAS (left alone)", "not kept".to_owned()),
        Answer::Refuse(_) => ("judge REFUSED", "not kept".to_owned()),
    };
    crate::trace::note(format!(
        "still_the_same: {step}: {seen}, environment {environment}"
    ));
    match answer {
        Answer::ServesThisFolder(now) if now == *helper => Ok(true),
        Answer::Refuse(stop) => Err(stop),
        Answer::ServesThisFolder(_) | Answer::LeaveAlone => Err(Stop::new(
            REASON,
            format!(
                "{} (process {}) is no longer what it was a moment ago",
                helper.process.exe_path, helper.pid
            ),
            texts::unidentified_process(),
        )),
    }
}

fn same_or<T: PartialEq + std::fmt::Debug>(before: &T, now: &T) -> String {
    if before == now {
        "same".to_owned()
    } else {
        format!("DIFFERENT ({before:?} then {now:?})")
    }
}

fn stop_one(ctx: &TakeoverContext<'_>, helper: &OldHelper) -> Result<bool, Stop> {
    let asked = u64::try_from(ctx.stop_timeout.as_millis()).unwrap_or(u64::MAX);
    let poll = u64::try_from(ctx.poll_interval.as_millis()).unwrap_or(u64::MAX);
    for (signal, wait) in [
        (StopSignal::Term, asked),
        (StopSignal::Kill, asked.min(2_000).max(poll)),
    ] {
        if !still_the_same(ctx, helper)? {
            // Gone before the first signal: it ended by itself.
            return Ok(signal == StopSignal::Kill);
        }
        let sent = ctx
            .processes
            .signal_verified(helper.pid, &helper.process, signal);
        if let Err(why) = sent {
            return Err(cannot_stop(ctx, helper, &why));
        }
        if ended_within(ctx, helper.pid, helper.process.start_time_ms, wait) {
            return Ok(true);
        }
    }
    Err(cannot_stop(ctx, helper, "it does not end"))
}

fn cannot_stop(ctx: &TakeoverContext<'_>, helper: &OldHelper, why: &str) -> Stop {
    Stop::new(
        REASON,
        format!(
            "the background helper could not be stopped ({}, process {}): {why}",
            helper.process.exe_path, helper.pid
        ),
        how_to_end(ctx.os),
    )
}

/// Whether exactly this process ends in time. Only a gone process, or another start time
/// under the same ID, counts as ended.
pub(super) fn ended_within(
    ctx: &TakeoverContext<'_>,
    pid: u32,
    start_time_ms: i64,
    wait_ms: u64,
) -> bool {
    let from = ctx.clock.monotonic_ms();
    loop {
        match ctx.processes.look(pid) {
            ProcProbe::Gone => return true,
            ProcProbe::Alive(now)
                if now.start_time_ms > 0 && now.start_time_ms != start_time_ms =>
            {
                return true;
            }
            _ => {}
        }
        let left = wait_ms.saturating_sub(ctx.clock.monotonic_ms().saturating_sub(from));
        if left == 0 {
            return false;
        }
        ctx.clock
            .sleep(ctx.poll_interval.min(Duration::from_millis(left)));
    }
}

/// The steps that end an old helper and its window without our own window, which is blocked
/// while this is shown. They leave the registration in place, so background earning is set
/// up again by the takeover.
fn how_to_end(os: TargetOs) -> String {
    texts::end_the_old_helper(os)
}
