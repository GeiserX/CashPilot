//! Which old programs still work on this data folder?
//!
//! One answer for every path: the first start, a start after `Done`, the stop, and the look
//! after it. A process is stopped only when its program, its data folder, its process ID and
//! its start time were read from that process itself. A record in the folder is no proof: it
//! is copied along with the folder, and then it names a process that serves the original.
//! What cannot be read makes the takeover refuse. It never leads to a weaker proof.

use super::Stop;
use super::old_vm::{self, GuardState};
use crate::paths::TargetOs;
use crate::process_probe::strip_linux_deleted_suffix;
use crate::takeover::{
    FolderComparison, ObservedProcessRole, ProcIdentity, ProcProbe, StopSignal, TakeoverContext,
    compare_folders, is_recorded_3x, is_unclassifiable_deleted_exe, matches_any_target,
    old_program_paths, path_basename, read_recorded_3x, same_path,
};
use std::path::PathBuf;

const REASON: &str = "old_helper_alive";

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

struct Known {
    /// The programs of the registration, the old record and an unfinished takeover.
    paths: Vec<String>,
    ours: Vec<crate::takeover::RecordedProcess>,
}

/// A note of ours, or of the old version, that says which programs to look at.
fn note(why: String) -> Stop {
    Stop::new(
        REASON,
        why,
        "if the text names a damaged file, delete that file: it only notes which CashPilot program ran last. Then open CashPilot again",
    )
}

fn unreadable(ctx: &TakeoverContext<'_>, why: String) -> Stop {
    Stop::new(REASON, why, how_to_end(ctx.os))
}

/// Every live old helper of this folder. `Err` when one process cannot be judged, or an old
/// window of this folder is open.
pub fn old_helpers(ctx: &TakeoverContext<'_>) -> Result<Vec<OldHelper>, Stop> {
    let known = Known {
        paths: old_program_paths(ctx).map_err(note)?,
        ours: read_recorded_3x(ctx.app_dir).map_err(note)?,
    };
    let mut found = Vec::new();
    for pid in ctx
        .processes
        .list_pids()
        .map_err(|e| unreadable(ctx, format!("cannot list the running programs: {e}")))?
    {
        match judge(ctx, &known, pid, ctx.processes.probe(pid)) {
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

    // Ours, by process ID and start time. A program started after this one from the same
    // file is ours too: it may not have recorded itself yet.
    if let Some(start) = start
        && (is_recorded_3x(&known.ours, pid, start)
            || (start >= ctx.own_start_time_ms
                && exe
                    .as_deref()
                    .is_some_and(|path| same_path(path, ctx.own_exe, ctx.os))))
    {
        return Answer::LeaveAlone;
    }
    let Some(exe) = exe else {
        return Answer::Refuse(unreadable(
            ctx,
            format!("the program of process {pid} cannot be read ({why})"),
        ));
    };
    if ctx.os == TargetOs::Windows
        && let Some(answer) = judge_guard(ctx, pid, &exe)
    {
        return answer;
    }
    if !may_be_old_desktop(ctx, known, &exe) {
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
        return refuse(format!("what it does cannot be read ({why})"));
    };
    if start.is_none() {
        return refuse("its start time cannot be read".to_owned());
    }
    match folder_of(ctx.os, &id) {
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
        ObservedProcessRole::Window => Answer::Refuse(Stop::new(
            REASON,
            format!("a CashPilot window of an earlier version is open ({exe}, process {pid})"),
            how_to_quit_window(ctx.os),
        )),
        ObservedProcessRole::Other => Answer::Refuse(Stop::new(
            REASON,
            format!("another CashPilot program works on this folder ({exe}, process {pid})"),
            "wait until it has finished, or quit it. Then open CashPilot again",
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
            "find out what this program is and quit it. Then open CashPilot again",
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
    let name = path_basename(strip_linux_deleted_suffix(exe).0).to_ascii_lowercase();
    // A process that is not ours to read has only a file name on Windows.
    if !exe.contains(['\\', '/'])
        && known
            .paths
            .iter()
            .any(|path| path_basename(path).eq_ignore_ascii_case(exe))
    {
        return true;
    }
    let name = name.strip_suffix(".exe").unwrap_or(&name).replace(' ', "-");
    // The installer has the name too. It is no Desktop, and it can be what started us.
    name.starts_with("cashpilot-desktop") && !name.contains("-setup")
}

/// The data folder a process uses: its own arguments, or its own environment. Nothing else.
fn folder_of(os: TargetOs, id: &ProcIdentity) -> Result<PathBuf, String> {
    if !id.argv_known {
        return Err("its arguments cannot be read".to_owned());
    }
    if let Some(dir) = id.data_dir.as_deref() {
        return if crate::paths::is_absolute_for(os, dir) {
            Ok(PathBuf::from(dir))
        } else {
            Err(format!("its data folder is a relative path ({dir})"))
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
        match stop_one(ctx, helper) {
            Ok(true) => stopped.push(helper.pid),
            Ok(false) => {}
            Err(stop) => return Err((stop, stopped)),
        }
    }
    match old_helpers(ctx) {
        Ok(left) if left.is_empty() => Ok(stopped),
        Ok(left) => {
            let stop = Stop::new(
                REASON,
                format!(
                    "the background helper of an earlier version runs again ({}, process {})",
                    left[0].process.exe_path, left[0].pid
                ),
                how_to_end(ctx.os),
            );
            Err((stop, stopped))
        }
        Err(stop) => Err((stop, stopped)),
    }
}

/// `true`: this is still the process that was judged, and all four parts are read again.
/// `false`: it has ended. `Err`: something of it cannot be read now, or changed.
fn still_the_same(ctx: &TakeoverContext<'_>, helper: &OldHelper) -> Result<bool, Stop> {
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
        paths: vec![helper.process.exe_path.clone()],
        ours: read_recorded_3x(ctx.app_dir).map_err(note)?,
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
            "the background helper of the earlier version could not be stopped ({}, process {}): {why}",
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

fn how_to_quit_window(os: TargetOs) -> &'static str {
    match os {
        TargetOs::MacOs => {
            "quit it from its icon in the menu bar, or with Command-Q. Then open CashPilot again"
        }
        TargetOs::Windows => {
            "right-click its icon beside the clock and choose Quit. Then open CashPilot again"
        }
        TargetOs::Linux => "quit it from its icon in the tray. Then open CashPilot again",
    }
}

/// The steps that end an old helper and its window without our own window, which is blocked
/// while this is shown. They leave the registration in place, so background earning is set
/// up again by the takeover.
fn how_to_end(os: TargetOs) -> String {
    let stop = match os {
        TargetOs::MacOs => format!(
            "open Terminal and run: launchctl bootout gui/$(id -u)/{}. If the program still runs, end it in Activity Monitor",
            crate::helper::DEFAULT_LABEL
        ),
        TargetOs::Windows => {
            "open Task Scheduler, go to Task Scheduler Library, CashPilot, right-click Helper and choose End. If the program still runs, end it in Task Manager".to_owned()
        }
        TargetOs::Linux => format!(
            "open a terminal and run: systemctl --user stop {}. If the program still runs, end it with: kill <process number>",
            crate::helper::LINUX_UNIT_NAME
        ),
    };
    format!("quit CashPilot from its icon. Then {stop}. Then open CashPilot again")
}

/// The steps that take a background earning setup away that this version cannot judge.
pub(super) fn how_to_turn_off(os: TargetOs) -> String {
    let remove = match os {
        TargetOs::MacOs => format!(
            "open Terminal and run: launchctl bootout gui/$(id -u)/{label}; rm ~/Library/LaunchAgents/{label}.plist",
            label = crate::helper::DEFAULT_LABEL
        ),
        TargetOs::Windows => {
            "open Task Scheduler, go to Task Scheduler Library, CashPilot, right-click Helper and choose End, then Delete".to_owned()
        }
        TargetOs::Linux => format!(
            "open a terminal and run: systemctl --user disable --now {unit}; rm ~/.config/systemd/user/{unit}",
            unit = crate::helper::LINUX_UNIT_NAME
        ),
    };
    format!("{remove}. Then open CashPilot again and turn background earning on in Settings")
}
