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
use crate::process_probe::{LINUX_NAME_BYTES, strip_linux_deleted_suffix};
use crate::takeover::{
    FolderComparison, ObservedProcessRole, ProcIdentity, ProcProbe, ProcessTable, StopSignal,
    TakeoverContext, compare_folders, is_recorded_3x, is_unclassifiable_deleted_exe,
    known_programs_of_ours, matches_any_target, old_program_paths, path_basename, read_recorded_3x,
    same_path,
};
use std::path::{Path, PathBuf};

const REASON: &str = "old_helper_alive";

/// How far two readings of one start time can lie apart: both add the clock ticks since the
/// boot to a boot time that is rounded to a second.
const SAME_START_MS: u64 = 2_000;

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
}

/// Whose helpers a look is for. The proof is the same for both.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// Of an earlier version. Processes of this version are left alone.
    Old,
    /// Of this version or a later one, for the change to another copy of the program.
    Ours,
}

struct Known {
    whose: Whose,
    /// The programs of the registration, the old record and an unfinished takeover, or for
    /// [`Whose::Ours`] the programs this version has run from on this folder.
    paths: Vec<String>,
    /// Process ID and start time of the old helper that noted itself last. They name it also
    /// when its program was renamed or hides its path. They never prove its folder.
    noted: Option<(u32, i64)>,
    ours: Vec<crate::takeover::RecordedProcess>,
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
    let known = Known {
        whose: Whose::Old,
        paths: old_program_paths(ctx)?,
        noted: read_helper_record_strict(ctx.app_dir)
            .ok()
            .flatten()
            .map(|rec| (rec.pid, rec.started)),
        ours: read_recorded_3x(ctx.app_dir).map_err(|e| list_stop(ctx, e))?,
    };
    look(ctx, &known)
}

/// Every live helper of this version on this folder, with the same proof. Another window of
/// ours is none.
pub fn own_helpers(ctx: &TakeoverContext<'_>) -> Result<Vec<OldHelper>, Stop> {
    let mut paths = known_programs_of_ours(ctx.app_dir).map_err(|e| list_stop(ctx, e))?;
    paths.push(ctx.own_exe.to_owned());
    let known = Known {
        whose: Whose::Ours,
        paths,
        noted: None,
        ours: Vec::new(),
    };
    look(ctx, &known)
}

fn look(ctx: &TakeoverContext<'_>, known: &Known) -> Result<Vec<OldHelper>, Stop> {
    let mut found = Vec::new();
    for pid in ctx.processes.list_pids().map_err(|e| {
        Stop::new(
            REASON,
            format!("cannot list the running programs: {e}"),
            texts::unidentified_process(),
        )
    })? {
        match judge(ctx, known, pid, ctx.processes.probe(pid)) {
            Answer::LeaveAlone => {}
            Answer::ServesThisFolder(helper) => found.push(helper),
            Answer::Refuse(stop) => return Err(stop),
        }
    }
    Ok(found)
}

fn judge(ctx: &TakeoverContext<'_>, known: &Known, pid: u32, probe: ProcProbe) -> Answer {
    if pid == ctx.own_pid || ctx.parent_pid == Some(pid) {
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
    // Ours, by process ID and start time. A program started after this one from the same
    // file is ours too: it may not have recorded itself yet.
    if known.whose == Whose::Old
        && let Some(start) = start
        && (is_recorded_3x(&known.ours, pid, start)
            || (start >= ctx.own_start_time_ms
                && exe
                    .as_deref()
                    .is_some_and(|path| same_path(path, ctx.own_exe, ctx.os))))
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
    let looked_for = match known.whose {
        Whose::Old => noted || may_be_old_desktop(ctx, known, &exe),
        Whose::Ours => {
            matches_any_target(&exe, &known.paths, ctx.os) || is_name_of(ctx.os, &known.paths, &exe)
        }
    };
    if !looked_for {
        return Answer::LeaveAlone;
    }

    let refuse = |why: String| {
        Answer::Refuse(Stop::new(
            REASON,
            format!("{exe} (process {pid}) still runs, and {why}"),
            how_to_end(ctx.os),
        ))
    };
    let Some(id) = id else {
        return Answer::Refuse(Stop::new(
            REASON,
            format!("{exe} (process {pid}) still runs, and what it does cannot be read ({why})"),
            texts::hidden_program(&how_to_end(ctx.os)),
        ));
    };
    if start.is_none() {
        return refuse("its start time cannot be read".to_owned());
    }
    match folder_of(ctx.os, known.whose, pid, &id) {
        Err(why) => return refuse(why),
        Ok(folder) => match compare_folders(&folder, ctx.app_dir, ctx.os) {
            FolderComparison::Different => return Answer::LeaveAlone,
            FolderComparison::Indeterminate(why) => {
                return refuse(format!("its data folder cannot be compared ({why})"));
            }
            FolderComparison::Same => {}
        },
    }
    match id.role {
        ObservedProcessRole::Daemon => Answer::ServesThisFolder(OldHelper { pid, process: id }),
        ObservedProcessRole::Window | ObservedProcessRole::Other if known.whose == Whose::Ours => {
            Answer::LeaveAlone
        }
        ObservedProcessRole::Window => Answer::Refuse(Stop::new(
            REASON,
            format!("a CashPilot window of an earlier version is open ({exe}, process {pid})"),
            texts::quit_the_old_window(ctx.os),
        )),
        ObservedProcessRole::Other => Answer::Refuse(Stop::new(
            REASON,
            format!("another CashPilot program works on this folder ({exe}, process {pid})"),
            texts::wait_for_the_other_program(),
        )),
        ObservedProcessRole::Unknown => refuse("its arguments cannot be read".to_owned()),
    }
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

/// A path we know an old version by, or a name a release gave its program.
fn may_be_old_desktop(ctx: &TakeoverContext<'_>, known: &Known, exe: &str) -> bool {
    if is_unclassifiable_deleted_exe(exe, ctx.os)
        || matches_any_target(exe, &known.paths, ctx.os)
        || same_path(exe, ctx.own_exe, ctx.os)
    {
        return true;
    }
    is_name_of(ctx.os, &known.paths, exe) || is_desktop_name(ctx.os, exe)
}

/// A name a release gave its program.
fn is_desktop_name(os: TargetOs, exe: &str) -> bool {
    const NAME: &str = "cashpilot-desktop";
    let name = path_basename(strip_linux_deleted_suffix(exe).0).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name).replace(' ', "-");
    // The installer has the name too. It is no Desktop, and it can be what started us.
    (name.starts_with(NAME) && !name.contains("-setup"))
        || (os == TargetOs::Linux && name == NAME[..LINUX_NAME_BYTES])
}

/// A process that is not ours to read has only a file name. Is it the name of one of `paths`?
/// On Linux it may be cut.
fn is_name_of(os: TargetOs, paths: &[String], exe: &str) -> bool {
    let is_name = |path: &String| {
        let name = path_basename(path);
        name.eq_ignore_ascii_case(exe)
            || (os == TargetOs::Linux
                && name.len() > LINUX_NAME_BYTES
                && String::from_utf8_lossy(&name.as_bytes()[..LINUX_NAME_BYTES]) == exe)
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
fn folder_of(os: TargetOs, whose: Whose, pid: u32, id: &ProcIdentity) -> Result<PathBuf, String> {
    if !id.argv_known {
        return Err("its arguments cannot be read".to_owned());
    }
    if let Some(dir) = id.data_dir.as_deref() {
        if !crate::paths::is_absolute_for(os, dir) {
            return Err(format!("its data folder is a relative path ({dir})"));
        }
        let knows_it = whose == Whose::Ours
            || read_recorded_3x(Path::new(dir))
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
        still_the_same(ctx, helper).map_err(|stop| (stop, Vec::new()))?;
    }
    for helper in helpers {
        match stop_one(ctx, Whose::Old, helper) {
            Ok(true) => stopped.push(helper.pid),
            Ok(false) => {}
            Err(stop) => return Err((stop, stopped)),
        }
    }
    match none_came_back(ctx) {
        Ok(()) => Ok(stopped),
        Err(stop) => Err((stop, stopped)),
    }
}

/// Stop helpers of ours, each one read again right before. A supervisor may start the
/// program it now has registered at once, so only these processes must be gone.
pub fn stop_own_helpers(ctx: &TakeoverContext<'_>, helpers: &[OldHelper]) -> Result<(), Stop> {
    for helper in helpers {
        still_the_same_of(ctx, Whose::Ours, helper)?;
    }
    for helper in helpers {
        stop_one(ctx, Whose::Ours, helper)?;
    }
    Ok(())
}

/// Whether the service manager may end the process `pid` that it runs for its job right now:
/// only when it is one of `helpers`, read again at this moment.
pub fn may_end(
    ctx: &TakeoverContext<'_>,
    helpers: &[OldHelper],
    pid: u32,
    ours: bool,
) -> Result<(), Stop> {
    let whose = if ours { Whose::Ours } else { Whose::Old };
    let same = match helpers.iter().find(|helper| helper.pid == pid) {
        Some(helper) => still_the_same_of(ctx, whose, helper)?,
        None => false,
    };
    if same {
        return Ok(());
    }
    Err(Stop::new(
        REASON,
        format!(
            "the system has started the background helper again since CashPilot looked (process {pid}), and nothing was stopped"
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

fn still_the_same(ctx: &TakeoverContext<'_>, helper: &OldHelper) -> Result<bool, Stop> {
    still_the_same_of(ctx, Whose::Old, helper)
}

/// `true`: this is still the process that was judged, and all four parts are read again.
/// `false`: it has ended. `Err`: something of it cannot be read now, or changed.
fn still_the_same_of(
    ctx: &TakeoverContext<'_>,
    whose: Whose,
    helper: &OldHelper,
) -> Result<bool, Stop> {
    let probe = ctx.processes.probe(helper.pid);
    match &probe {
        ProcProbe::Gone => return Ok(false),
        ProcProbe::Alive(now)
            if now.start_time_ms > 0 && now.start_time_ms != helper.process.start_time_ms =>
        {
            // The ID belongs to another process now. The look at the end judges that.
            return Ok(false);
        }
        _ => {}
    }
    let known = Known {
        whose,
        paths: vec![helper.process.exe_path.clone()],
        noted: None,
        ours: read_recorded_3x(ctx.app_dir).map_err(|e| list_stop(ctx, e))?,
    };
    match judge(ctx, &known, helper.pid, probe) {
        Answer::ServesThisFolder(now) if now == *helper => Ok(true),
        Answer::Refuse(stop) => Err(stop),
        Answer::ServesThisFolder(_) | Answer::LeaveAlone => Err(Stop::new(
            REASON,
            format!(
                "{} (process {}) is no longer what it was a moment ago",
                helper.process.exe_path, helper.pid
            ),
            how_to_end(ctx.os),
        )),
    }
}

fn stop_one(ctx: &TakeoverContext<'_>, whose: Whose, helper: &OldHelper) -> Result<bool, Stop> {
    let asked = u64::try_from(ctx.stop_timeout.as_millis()).unwrap_or(u64::MAX);
    let poll = u64::try_from(ctx.poll_interval.as_millis()).unwrap_or(u64::MAX);
    for (signal, wait) in [
        (StopSignal::Term, asked),
        (StopSignal::Kill, asked.min(2_000).max(poll)),
    ] {
        if !still_the_same_of(ctx, whose, helper)? {
            // Gone before the first signal: it ended by itself.
            return Ok(signal == StopSignal::Kill);
        }
        let sent = ctx
            .processes
            .signal_verified(helper.pid, &helper.process, signal);
        if let Err(why) = sent {
            return Err(cannot_stop(ctx, helper, &why));
        }
        if ended_within(ctx, helper, wait) {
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
fn ended_within(ctx: &TakeoverContext<'_>, helper: &OldHelper, wait_ms: u64) -> bool {
    let from = ctx.clock.monotonic_ms();
    loop {
        match ctx.processes.probe(helper.pid) {
            ProcProbe::Gone => return true,
            ProcProbe::Alive(now)
                if now.start_time_ms > 0 && now.start_time_ms != helper.process.start_time_ms =>
            {
                return true;
            }
            _ => {}
        }
        if ctx.clock.monotonic_ms().saturating_sub(from) >= wait_ms {
            return false;
        }
        ctx.clock.sleep(ctx.poll_interval);
    }
}

/// The steps that end an old helper and its window without our own window, which is blocked
/// while this is shown. They leave the registration in place, so background earning is set
/// up again by the takeover.
fn how_to_end(os: TargetOs) -> String {
    texts::end_the_old_helper(os)
}
