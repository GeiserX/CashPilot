//! A service of the earlier version that runs without Docker, today Mysterium.
//!
//! The earlier version starts the node without a data folder of its own, so the identity of the
//! node lies in the home folder of the account: `~/.mysterium/keystore`. This version starts the
//! same program with the same arguments, and so with the same identity. A takeover therefore moves
//! nothing. Before it stops anything it
//!
//! - makes sure that it knows everything about the node: its program, its process, its identity,
//! - keeps a checked copy of the identity in `backups/`.
//!
//! As its last step before `Done` it ends the node and makes sure that none is left. It starts none and
//! leaves the list as it is: the list says what the user wanted, and this version starts by it
//! once the takeover is done ([`may_start`]). What is not known for sure refuses.

use super::helpers::{ended_within, is_name_of};
use super::{Stop, guard, texts, work};
use crate::crypto::{
    NativeRegistry, NativeRegistryEntry, load_native_registry, read_regular_file_nonblocking,
};
use crate::fault::reached;
use crate::paths::TargetOs;
use crate::takeover::{
    ProcIdentity, ProcProbe, StopSignal, TakeoverContext, TakeoverState, read_takeover_record,
    same_path,
};
use crate::uninstall::{StartMark, comparable_path};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The only service that the earlier version runs without Docker.
const MYSTERIUM: &str = "mysterium";
/// The folder of the node in the home folder of the account.
const NODE_FOLDER: &str = ".mysterium";
/// The settings of the node, which can name another data folder.
const NODE_SETTINGS: &str = "config-mainnet.toml";
/// The start of the name of every key file.
const KEY_PREFIX: &str = "UTC--";
/// Which of its identities the node uses.
const REMEMBERED: &str = "remember.json";
const COPY_PREFIX: &str = "identity-";
const OTHER_FOLDER: &str = "it uses another data folder than usual";

/// The files of an identity with what is in them.
type Identity = BTreeMap<String, String>;

/// A node that this version can take over.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    slug: String,
    entry: NativeRegistryEntry,
    /// The program, also as the system names it when the data folder is behind a link.
    programs: Vec<PathBuf>,
    home: PathBuf,
}

/// The variable that says which folder is the home, for the node as for this program.
fn home_variable(os: TargetOs) -> &'static str {
    match os {
        TargetOs::Windows => "USERPROFILE",
        TargetOs::MacOs | TargetOs::Linux => "HOME",
    }
}

/// The home folder of this process, for who asks about a folder without an environment.
pub(super) fn own_home() -> BTreeMap<String, String> {
    let name = home_variable(TargetOs::current());
    let home = std::env::var(name).ok();
    home.map(|home| (name.to_owned(), home))
        .into_iter()
        .collect()
}

/// The services without Docker, or why one of them cannot be taken over. It only reads.
/// `listed` are the services that the database names as such.
pub(super) fn nodes(
    app_dir: &Path,
    env: &BTreeMap<String, String>,
    os: TargetOs,
    list: NativeRegistry,
    listed: &[String],
) -> Result<Vec<Node>, Stop> {
    if let Some(slug) = listed.iter().find(|slug| !list.entries.contains_key(*slug)) {
        return Err(stays(&format!("{slug} is not in native/state.json")));
    }
    list.entries
        .into_iter()
        .map(|(slug, entry)| {
            if !listed.contains(&slug) {
                return Err(stays(&format!(
                    "{slug} is in native/state.json, but not among the services"
                )));
            }
            node(app_dir, env, os, &slug, entry).map_err(|why| stays(&format!("{slug}: {why}")))
        })
        .collect()
}

/// The earlier version keeps its service. No text repeats a part of the list: it holds logins.
fn stays(why: &str) -> Stop {
    Stop::new(
        guard::REASON,
        format!("{} ({why})", texts::runs_without_docker()),
        texts::keep_the_earlier_version(),
    )
}

fn node(
    app_dir: &Path,
    env: &BTreeMap<String, String>,
    os: TargetOs,
    slug: &str,
    entry: NativeRegistryEntry,
) -> Result<Node, String> {
    if slug != MYSTERIUM || entry.slug != slug {
        return Err("this version does not know such a service".to_owned());
    }
    if crate::uninstall::may_be_starting(&entry) {
        return Err("a start of it was not confirmed".to_owned());
    }
    if !["running", "stopped"].contains(&entry.desired.as_str()) {
        return Err("the list does not say whether it shall run".to_owned());
    }
    let program = Path::new(&entry.bin_path);
    // Both ways without a link: the program is really the one in this data folder.
    let place = place_of_the_program(os);
    let real = fs::canonicalize(app_dir).map(|app| app.join(&place));
    let real = real.map_err(|e| format!("the data folder cannot be read ({e})"))?;
    let found =
        fs::canonicalize(program).map_err(|e| format!("its program cannot be read ({e})"))?;
    if found != real || !found.is_file() {
        return Err("its program is not in this data folder".to_owned());
    }
    let mark = read_regular_file_nonblocking(&real.with_file_name(".verified-sha256"));
    if entry.sha256.trim().is_empty()
        || !mark.is_ok_and(|mark| mark.trim().eq_ignore_ascii_case(entry.sha256.trim()))
    {
        return Err("its program is not the one that was installed".to_owned());
    }
    let home = home_of(env, os).ok_or("the home folder of this account is not known")?;
    keeps_the_usual_folder(&entry, &home)?;
    let node = Node {
        slug: slug.to_owned(),
        programs: vec![program.to_owned(), found],
        entry,
        home,
    };
    node.identity()?;
    Ok(node)
}

/// The program in the data folder.
fn place_of_the_program(os: TargetOs) -> PathBuf {
    let name = match os {
        TargetOs::Windows => "myst.exe",
        TargetOs::MacOs | TargetOs::Linux => "myst",
    };
    Path::new("native").join(MYSTERIUM).join(name)
}

/// Windows does not tell capital letters in the name of a variable from small ones.
fn home_of(env: &BTreeMap<String, String>, os: TargetOs) -> Option<PathBuf> {
    let wanted = home_variable(os);
    let (_, home) = env.iter().find(|(name, _)| match os {
        TargetOs::Windows => name.eq_ignore_ascii_case(wanted),
        TargetOs::MacOs | TargetOs::Linux => *name == wanted,
    })?;
    let home = PathBuf::from(home);
    home.is_absolute().then_some(home)
}

fn sets_the_home(entry: &NativeRegistryEntry) -> bool {
    entry.env.iter().any(|var| {
        let name = var.split('=').next().unwrap_or_default();
        ["HOME", "USERPROFILE"]
            .iter()
            .any(|home| name.eq_ignore_ascii_case(home))
    })
}

/// `Err` tells the user that the node of `entry` has its identity in another home folder. A
/// takeover does not say so while that node is stopped. Without that variable the node would make
/// a new identity, so who changes the variables of an entry asks first.
pub fn has_the_usual_home(entry: &NativeRegistryEntry) -> Result<(), String> {
    if !sets_the_home(entry) {
        return Ok(());
    }
    let stop = stays(&format!("{}: {OTHER_FOLDER}", entry.slug));
    Err(texts::cause_and_steps(&stop.cause, &stop.next))
}

/// The node takes its data folder from its arguments, then from its settings, then from the home
/// folder. The earlier version leaves it to the home folder.
fn keeps_the_usual_folder(entry: &NativeRegistryEntry, home: &Path) -> Result<(), String> {
    let other = || Err(OTHER_FOLDER.to_owned());
    let names_a_folder = |arg: &String| {
        let flag = arg.trim_start_matches('-');
        flag.len() < arg.len()
            && ["data-dir", "config-dir"].contains(&flag.split('=').next().unwrap_or_default())
    };
    if entry.args.iter().any(names_a_folder) || sets_the_home(entry) {
        return other();
    }
    let settings = home.join(NODE_FOLDER).join(NODE_SETTINGS);
    match read_regular_file_nonblocking(&settings) {
        Ok(text) if text.contains("data-dir") => other(),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot read {}: {e}", settings.display())),
    }
}

impl Node {
    pub(super) fn slug(&self) -> &str {
        &self.slug
    }

    fn keystore(&self) -> PathBuf {
        self.home.join(NODE_FOLDER).join("keystore")
    }

    /// Every file of the identity, with at least one key, each of them whole. The node passes over
    /// a folder, a hidden file and what an editor leaves behind, so this does too.
    fn identity(&self) -> Result<Identity, String> {
        let folder = self.keystore();
        let no_place = |e: std::io::Error| {
            format!(
                "the identity of the node cannot be read in {}: {e}",
                folder.display()
            )
        };
        let mut files = Identity::new();
        for file in fs::read_dir(&folder).map_err(no_place)? {
            let file = file.map_err(no_place)?;
            let name = file.file_name().into_string();
            let name = name.map_err(|name| format!("cannot read the name {}", name.display()))?;
            if name.starts_with('.') || name.ends_with('~') || file.path().is_dir() {
                continue;
            }
            match read_regular_file_nonblocking(&file.path()) {
                Ok(text) => {
                    files.insert(name, text);
                }
                // No text, so no key: an archive or a file of the system. The node passes over it.
                Err(e)
                    if e.kind() == ErrorKind::InvalidData
                        && !name.starts_with(KEY_PREFIX)
                        && name != REMEMBERED => {}
                Err(e) => {
                    let path = folder.join(&name);
                    return Err(format!("cannot read {}: {e}", path.display()));
                }
            }
        }
        let mut keys = Vec::new();
        for (name, text) in &files {
            match address_of_key(text) {
                Some(key) => keys.push(key),
                None if name.starts_with(KEY_PREFIX) => {
                    return Err(format!("{} is damaged", folder.join(name).display()));
                }
                None => {}
            }
        }
        if keys.is_empty() {
            return Err(format!("the node has no identity in {}", folder.display()));
        }
        // Without the key of the identity that it remembers, the node makes a new one.
        if let Some(text) = files.get(REMEMBERED)
            && !remembered(text).is_some_and(|address| keys.contains(&address))
        {
            return Err(format!(
                "{} does not name an identity whose key is there",
                folder.join(REMEMBERED).display()
            ));
        }
        Ok(files)
    }

    /// The process of this node. `Err` when something runs that may be it and is not known.
    /// The start time in the list is not asked about: on Linux it moves with the clock of the
    /// computer, and nobody else runs a program out of this data folder.
    fn running(&self, ctx: &TakeoverContext<'_>) -> Result<Option<(u32, ProcIdentity)>, Stop> {
        let doubt = |pid: u32, why: &str| {
            guard::unknown(
                format!("{} may run as process {pid}, and {why}", self.slug),
                texts::unidentified_process(),
            )
        };
        let noted = noted_pid(&self.entry);
        let mut found = None;
        for pid in other_processes(ctx)? {
            match ctx.processes.probe(pid) {
                ProcProbe::Gone => {}
                ProcProbe::Alive(id) if is_program(&self.programs, &id.exe_path, ctx.os) => {
                    if noted != Some(pid) {
                        return Err(doubt(pid, "the earlier version has not noted it"));
                    }
                    self.uses_this_home(ctx, pid, &id)
                        .map_err(|why| doubt(pid, why))?;
                    found = Some((pid, id));
                }
                ProcProbe::Alive(_) => {}
                ProcProbe::Unreadable {
                    exe_path, reason, ..
                } => {
                    // The noted start time does not tell: on Linux it moves with the clock.
                    let exe = exe_path.as_deref();
                    if may_be(&self.programs, exe, noted == Some(pid), ctx.os)
                        && !ctx.processes.is_of_another_account(pid)
                    {
                        return Err(doubt(pid, &format!("it cannot be read ({reason})")));
                    }
                }
            }
        }
        Ok(found)
    }

    /// Windows does not show the environment of another program. There the system itself gives
    /// every program of an account the same home folder, so the account is the answer.
    fn uses_this_home(
        &self,
        ctx: &TakeoverContext<'_>,
        pid: u32,
        id: &ProcIdentity,
    ) -> Result<(), &'static str> {
        if ctx.os == TargetOs::Windows && !id.env_known {
            return match ctx.processes.is_of_this_account(pid) {
                true => Ok(()),
                false => Err("nothing says that this account runs it"),
            };
        }
        if !id.env_known {
            return Err("which identity it uses cannot be read");
        }
        match home_of(&id.env_vars, ctx.os) {
            Some(home) if self.is_home(&home) => Ok(()),
            _ => Err("it uses the identity of another home folder"),
        }
    }

    fn is_home(&self, home: &Path) -> bool {
        let real = |path: &Path| fs::canonicalize(path).ok();
        home == self.home || (real(home).is_some() && real(home) == real(&self.home))
    }

    fn unread(&self, why: &str) -> Stop {
        guard::unknown(
            format!("{}: {why}", self.slug),
            texts::keep_the_earlier_version(),
        )
    }
}

fn is_program(programs: &[PathBuf], exe: &str, os: TargetOs) -> bool {
    programs.iter().any(|program| match os {
        // The real path of a file has `\\?\` in front there, and that of a process has not.
        TargetOs::Windows => comparable_path(program) == comparable_path(Path::new(exe)),
        _ => same_path(exe, &program.display().to_string(), os),
    })
}

/// Whether a process of which the system tells only this can be the node. Of some it tells the
/// file name without its folder, and of others nothing.
fn may_be(programs: &[PathBuf], exe: Option<&str>, is_noted: bool, os: TargetOs) -> bool {
    let names = || -> Vec<String> {
        programs
            .iter()
            .map(|path| path.display().to_string())
            .collect()
    };
    match exe.filter(|exe| !exe.trim().is_empty()) {
        Some(exe) => is_program(programs, exe, os) || is_name_of(os, &names(), exe),
        None => is_noted,
    }
}

fn noted_pid(entry: &NativeRegistryEntry) -> Option<u32> {
    u32::try_from(entry.pid).ok().filter(|pid| *pid > 0)
}

fn other_processes(ctx: &TakeoverContext<'_>) -> Result<Vec<u32>, Stop> {
    let mut pids = ctx.processes.list_pids().map_err(|e| {
        guard::unknown(
            format!("cannot list the running programs: {e}"),
            texts::unidentified_process(),
        )
    })?;
    pids.retain(|pid| *pid != ctx.own_pid);
    Ok(pids)
}

/// What an earlier version left in a folder where this one may have worked already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeftBehind {
    /// Nothing, or the node is one that this version started.
    Nothing,
    /// A node that does not run. The earlier version may have given it another identity.
    Stopped,
    /// A node that runs, or something that can be it.
    Runs,
}

/// This version notes `ownGroup` with each process that it starts, and `starting` before that. An
/// earlier version knows neither, and it drops them from the whole list when it writes.
fn is_of_this_version(entry: &NativeRegistryEntry) -> bool {
    entry.extra.get("ownGroup") == Some(&serde_json::Value::Bool(true))
        || crate::uninstall::may_be_starting(entry)
}

/// Ask the list and the running programs, because an earlier version that was opened in between
/// can have left nothing else. `Err` when a node runs that is not in the list: nothing says then
/// what it is, and a second one could start beside it. It only reads.
pub(super) fn left_behind(
    ctx: &TakeoverContext<'_>,
    list: &NativeRegistry,
) -> Result<LeftBehind, Stop> {
    let entry = list.entries.get(MYSTERIUM);
    if entry.is_some_and(is_of_this_version) {
        return Ok(LeftBehind::Nothing);
    }
    let folder = fs::symlink_metadata(ctx.app_dir.join("native"));
    if entry.is_none() && folder.is_err_and(|e| e.kind() == ErrorKind::NotFound) {
        return Ok(LeftBehind::Nothing);
    }
    let place = place_of_the_program(ctx.os);
    let mut programs = vec![ctx.app_dir.join(&place)];
    programs.extend(fs::canonicalize(ctx.app_dir).map(|app| app.join(&place)));
    programs.extend(entry.map(|entry| PathBuf::from(&entry.bin_path)));
    let noted = entry.and_then(noted_pid);
    let can_be_it = |pid: &u32| match ctx.processes.probe(*pid) {
        ProcProbe::Gone => false,
        ProcProbe::Alive(id) => is_program(&programs, &id.exe_path, ctx.os),
        ProcProbe::Unreadable { exe_path, .. } => {
            may_be(&programs, exe_path.as_deref(), noted == Some(*pid), ctx.os)
                && !ctx.processes.is_of_another_account(*pid)
        }
    };
    match (entry, other_processes(ctx)?.into_iter().find(can_be_it)) {
        (None, None) => Ok(LeftBehind::Nothing),
        (Some(_), None) => Ok(LeftBehind::Stopped),
        (Some(_), Some(_)) => Ok(LeftBehind::Runs),
        (None, Some(pid)) => Err(guard::unknown(
            format!("{MYSTERIUM} may run as process {pid}, and it is not in native/state.json"),
            texts::restart_this_computer(),
        )),
    }
}

/// The address of a key file, when it has a key too.
fn address_of_key(text: &str) -> Option<String> {
    let key: serde_json::Value = serde_json::from_str(text).ok()?;
    let has_key = ["crypto", "Crypto"].iter().any(|name| {
        key[*name]["ciphertext"]
            .as_str()
            .is_some_and(|c| !c.is_empty())
    });
    address(key["address"].as_str()?).filter(|_| has_key)
}

fn remembered(text: &str) -> Option<String> {
    let cache: serde_json::Value = serde_json::from_str(text).ok()?;
    address(cache["identity"]["address"].as_str()?)
}

/// An address in one form: the node writes it with `0x`, a key file without.
fn address(text: &str) -> Option<String> {
    let text = text.to_ascii_lowercase();
    let digits = text.strip_prefix("0x").unwrap_or(&text);
    (digits.len() == 40 && digits.bytes().all(|b| b.is_ascii_hexdigit())).then(|| digits.to_owned())
}

/// Everything about the nodes is known. It only reads.
pub(super) fn check(ctx: &TakeoverContext<'_>, nodes: &[Node]) -> Result<(), Stop> {
    nodes
        .iter()
        .try_for_each(|node| node.running(ctx).map(drop))
}

/// Keep a copy of each identity, and read it back.
pub(super) fn keep_identities(app_dir: &Path, nodes: &[Node]) -> Result<(), Stop> {
    nodes.iter().try_for_each(|node| {
        let identity = node.identity().map_err(|why| node.unread(&why))?;
        keep(app_dir, node, &identity)?;
        // The node runs, and it may have written meanwhile.
        match node.identity() {
            Ok(now) if now == identity => Ok(()),
            Ok(_) => Err(node.unread("its identity changes right now")),
            Err(why) => Err(node.unread(&why)),
        }
    })
}

/// The copy is named after what is in it, so the same identity has one copy, and another one never
/// takes its place.
fn keep(app_dir: &Path, node: &Node, identity: &Identity) -> Result<(), Stop> {
    let mut digest = Sha256::new();
    for text in identity.iter().flat_map(|(name, text)| [name, text]) {
        digest.update((text.len() as u64).to_le_bytes());
        digest.update(text);
    }
    let digest: String = digest.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("{COPY_PREFIX}{}-{digest}", node.slug);
    work::keep_files(app_dir, &name, identity)
}

/// End each node that runs, and make sure that its identity is still there. The list stays as it
/// is. [`none_runs`] says whether one is left.
pub(super) fn stop(ctx: &TakeoverContext<'_>, nodes: &[Node]) -> Result<(), Stop> {
    for node in nodes {
        // The earlier version may have started it again since the first look.
        let list = load_native_registry(ctx.app_dir).map_err(|why| node.unread(&why))?;
        let entry = list.and_then(|mut list| list.entries.remove(&node.slug));
        let now = Node {
            entry: entry.ok_or_else(|| node.unread("it is no longer in native/state.json"))?,
            slug: node.slug.clone(),
            programs: node.programs.clone(),
            home: node.home.clone(),
        };
        if let Some((pid, id)) = now.running(ctx)? {
            reached("end", Path::new(&node.slug)).map_err(|e| now.unread(&e.to_string()))?;
            end(ctx, &now, pid, &id)?;
        }
        let identity = now.identity().map_err(|why| now.unread(&why))?;
        keep(ctx.app_dir, &now, &identity)?;
    }
    Ok(())
}

/// The earlier version can have started one again while the last one ended.
pub(super) fn none_runs(ctx: &TakeoverContext<'_>, nodes: &[Node]) -> Result<(), Stop> {
    nodes.iter().try_for_each(|node| match node.running(ctx)? {
        Some((pid, _)) => Err(does_not_end(node, pid, "it runs again")),
        None => Ok(()),
    })
}

fn end(ctx: &TakeoverContext<'_>, node: &Node, pid: u32, id: &ProcIdentity) -> Result<(), Stop> {
    // It counts only when the process is still the one that was looked at.
    let mark = ctx.processes.start_mark(pid).filter(|_| {
        matches!(ctx.processes.look(pid), ProcProbe::Alive(now)
            if now.start_time_ms == id.start_time_ms && now.exe_path == id.exe_path)
    });
    let mut id = id.clone();
    let asked = u64::try_from(ctx.stop_timeout.as_millis()).unwrap_or(u64::MAX);
    let poll = u64::try_from(ctx.poll_interval.as_millis()).unwrap_or(u64::MAX);
    for (signal, wait) in [
        (StopSignal::Term, asked),
        (StopSignal::Kill, asked.min(2_000).max(poll)),
    ] {
        // Again only when the clock was set, which nobody does all the time.
        for _ in 0..3 {
            let sent = ctx.processes.signal_verified(pid, &id, signal);
            if !ended_within(ctx, pid, id.start_time_ms, wait) {
                sent.map_err(|why| does_not_end(node, pid, &why))?;
                break;
            }
            match after_a_clock_change(ctx, node, pid, mark.as_ref())? {
                Some(now) => id = now,
                None => return Ok(()),
            }
        }
    }
    Err(does_not_end(node, pid, "it does not end"))
}

/// On Linux the start time of a process moves with the clock of the computer. So one with another
/// time under the same number is a new process, or still the same. The mark tells. `None`: the
/// node ended, and what has its number now is left alone.
fn after_a_clock_change(
    ctx: &TakeoverContext<'_>,
    node: &Node,
    pid: u32,
    mark: Option<&StartMark>,
) -> Result<Option<ProcIdentity>, Stop> {
    let now = ctx.processes.look(pid);
    // After the look, so the look was at the process with this mark.
    if mark.is_none() || ctx.processes.start_mark(pid).as_ref() != mark {
        return Ok(None);
    }
    match now {
        ProcProbe::Alive(id) if is_program(&node.programs, &id.exe_path, ctx.os) => Ok(Some(id)),
        // A process that has ended keeps its mark until its parent has asked for it.
        ProcProbe::Gone | ProcProbe::Alive(_) => Ok(None),
        ProcProbe::Unreadable { reason, .. } => Err(does_not_end(
            node,
            pid,
            &format!("it can no longer be read ({reason})"),
        )),
    }
}

fn does_not_end(node: &Node, pid: u32, why: &str) -> Stop {
    Stop::new(
        guard::REASON_UNKNOWN,
        format!("{} (process {pid}) could not be stopped: {why}", node.slug),
        texts::restart_this_computer(),
    )
}

/// Whether this version may start a service without Docker in `app_dir`: the last takeover ended,
/// and none is open. While one is open the old node can still run. `Err` tells the user what is the
/// matter and what to do. Who starts one asks each time, because an earlier version can come back.
pub fn may_start(app_dir: &Path) -> Result<(), String> {
    if super::flow::is_not_through(app_dir) {
        return Err(texts::folder_not_checked());
    }
    let unread = |cause: &str, next: &str| {
        let cause = texts::one_line(cause);
        texts::cause_and_steps(cause.trim_end_matches('.'), next)
    };
    if super::start::unfinished_takeover(app_dir).map_err(|stop| unread(&stop.cause, &stop.next))? {
        return Err(texts::takeover_not_finished());
    }
    let record = read_takeover_record(app_dir)
        .map_err(|why| unread(&why, &texts::data_folder_unreadable()))?;
    match record {
        Some(record) if record.state == TakeoverState::Done => Ok(()),
        _ => Err(texts::folder_not_checked()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows writes the name in capital letters, and a program may write it in another way.
    #[test]
    fn the_home_is_found_as_the_system_finds_it() {
        let place = std::env::temp_dir();
        for (name, os, found) in [
            ("USERPROFILE", TargetOs::Windows, true),
            ("UserProfile", TargetOs::Windows, true),
            ("HOME", TargetOs::Windows, false),
            ("HOME", TargetOs::Linux, true),
            ("Home", TargetOs::Linux, false),
        ] {
            let env = BTreeMap::from([(name.to_owned(), place.display().to_string())]);
            let home = found.then(|| place.clone());
            assert_eq!(home_of(&env, os), home, "{name} {os:?}");
        }
    }

    /// The data folder on another drive, behind a link: the system names the process by its real
    /// place, and the real path of the file has another beginning.
    #[test]
    fn a_program_behind_a_link_is_known_on_windows() {
        let programs = [
            r"C:\Users\Me\CashPilot\native\mysterium\myst.exe",
            r"\\?\D:\CashPilot\native\mysterium\myst.exe",
        ]
        .map(PathBuf::from);
        for (exe, is) in [
            (r"D:\CashPilot\native\mysterium\myst.exe", true),
            (r"d:\cashpilot\native\mysterium\MYST.exe", true),
            (r"C:\Users\Me\CashPilot\native\mysterium\myst.exe", true),
            (r"D:\Other\native\mysterium\myst.exe", false),
        ] {
            assert_eq!(is_program(&programs, exe, TargetOs::Windows), is, "{exe}");
        }
    }

    /// Nothing but a name is known of a process with special rights.
    #[test]
    fn a_process_that_hides_its_place_may_be_the_node() {
        let programs = [PathBuf::from("/a/native/mysterium/myst")];
        for (exe, noted, wanted) in [
            (Some("myst"), false, true),
            (Some("/a/native/mysterium/myst"), false, true),
            (None, true, true),
            (Some(" "), true, true),
            (None, false, false),
            (Some("bash"), true, false),
            (Some("/usr/bin/myst"), true, false),
        ] {
            let answer = may_be(&programs, exe, noted, TargetOs::Linux);
            assert_eq!(answer, wanted, "{exe:?} {noted}");
        }
    }
}
