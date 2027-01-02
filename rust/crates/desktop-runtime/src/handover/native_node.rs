//! A service of the earlier version that runs without Docker, today Mysterium.
//!
//! The earlier version starts the node without a data folder of its own, so the identity of the
//! node lies in the home folder of the account: `~/.mysterium/keystore`. This version starts the
//! same program on the same folder, and so with the same identity. A takeover therefore moves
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
    NativeRegistry, NativeRegistryEntry, load_native_registry, open_regular_lock_file,
    read_regular_file_nonblocking,
};
use crate::fault::reached;
use crate::paths::TargetOs;
use crate::process_probe;
use crate::takeover::{
    OsProcessTable, ProcIdentity, ProcProbe, ProcessTable, StopSignal, TakeoverContext,
    TakeoverState, path_basename, read_takeover_record, same_path,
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
/// In the folder of the node. The node passes over a hidden file.
const LOCK_FILE: &str = ".cashpilot.lock";
const UNKNOWN_FOLDER: &str = "the identity folder of this node is not known, so it was not started";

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

/// Whether the arguments of a node choose the folder of its data or of its settings.
fn names_a_folder(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let flag = arg.trim_start_matches('-');
        flag.len() < arg.len()
            && ["data-dir", "config-dir"].contains(&flag.split('=').next().unwrap_or_default())
    })
}

/// `Err` tells the user that the node of `entry` has its identity in another folder. A takeover
/// does not say so while that node is stopped. With other arguments or without that variable the
/// node would make a new identity, so who changes or replaces an entry asks first.
pub fn has_the_usual_folder(entry: &NativeRegistryEntry) -> Result<(), String> {
    if !names_a_folder(&entry.args) && !sets_the_home(entry) {
        return Ok(());
    }
    let stop = stays(&format!("{}: {OTHER_FOLDER}", entry.slug));
    Err(texts::cause_and_steps(&stop.cause, &stop.next))
}

/// The node takes its data folder from its arguments, then from its settings, then from the home
/// folder. The earlier version leaves it to the home folder.
fn keeps_the_usual_folder(entry: &NativeRegistryEntry, home: &Path) -> Result<(), String> {
    let other = || Err(OTHER_FOLDER.to_owned());
    if names_a_folder(&entry.args) || sets_the_home(entry) {
        return other();
    }
    let settings = home.join(NODE_FOLDER).join(NODE_SETTINGS);
    match read_regular_file_nonblocking(&settings) {
        Ok(text) => match folder_in_the_settings(&text) {
            Ok(None) => Ok(()),
            Ok(Some(_)) => other(),
            Err(()) => Err(format!(
                "cannot read its settings in {}",
                settings.display()
            )),
        },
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
pub fn is_of_this_version(entry: &NativeRegistryEntry) -> bool {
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

/// Check a stopped container's keystore in memory. Never extract files or put
/// their contents in an error. As on the host, a remembered address needs its key.
pub fn restored_mystnodes_identity(archive: &[u8]) -> Option<String> {
    let mut keys = Vec::new();
    let mut selected = None;
    for entry in cashpilot_backup::archive::read_entries(archive).ok()? {
        if entry.kind == '5' {
            continue;
        }
        let name = entry.name.strip_prefix("keystore/")?;
        if name.contains('/') || name.starts_with('.') || name.ends_with('~') {
            continue;
        }
        if entry.kind != '0' {
            return None;
        }
        let text = match std::str::from_utf8(&entry.data) {
            Ok(text) => text,
            // No text, so no key: an archive or a file of the system.
            Err(_) if !name.starts_with(KEY_PREFIX) && name != REMEMBERED => continue,
            Err(_) => return None,
        };
        if name == REMEMBERED {
            if selected.replace(remembered(text)?).is_some() {
                return None;
            }
        } else if let Some(key) = address_of_key(text) {
            keys.push(key);
        } else if name.starts_with(KEY_PREFIX) {
            return None;
        }
    }
    match selected {
        Some(id) => keys.contains(&id).then_some(id),
        None if keys.len() == 1 => keys.pop(),
        None => None,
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
    work::keep_files(app_dir, &name, &node.keystore(), identity)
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

/// The identity folder of a node is taken, by every CashPilot and whatever its data folder is. It
/// is free again when nobody has this file open any more.
#[derive(Debug)]
pub struct Alone {
    lock: fs::File,
    /// By its real place, whatever way led there. A path that is no exact text cannot be named to
    /// the node, so [`lock_folder`] refuses it.
    folder: String,
}

impl Alone {
    /// `args` for a start with this identity. The node reads its settings again when it starts, and
    /// they can name another folder by then. Its arguments win over them, so they name the folder
    /// that is taken. Only the start gets this. The list keeps `args`, as an earlier version knows
    /// them. The node takes this option only before its command, so it goes first.
    pub fn arguments(&self, args: &[String]) -> Vec<String> {
        let folder = format!("--data-dir={}", self.folder);
        std::iter::once(folder)
            .chain(args.iter().cloned())
            .collect()
    }

    /// The process that `cmd` starts gets the lock too, and so does the program that it becomes.
    /// So the identity is taken for as long as the node lives, also when this app ends between
    /// two steps of the start. Every other process that this app starts does not get it.
    ///
    /// Windows needs none of it: there the node has its own name from the moment it is made, and
    /// it does not run before the app has said yes.
    pub fn hand_on(&self, cmd: &mut std::process::Command) {
        #[cfg(unix)]
        crate::process_probe::inherit_file(cmd, &self.lock);
        #[cfg(not(unix))]
        let _ = (cmd, &self.lock);
    }
}

/// Whether a node may start with its identity: no other node of this account has it. Two nodes
/// with one identity can cost the user both the earnings and the good name of the node.
///
/// The answer holds as long as the [`Alone`] is kept, which must be until the new node runs: it has
/// the lock then ([`Alone::hand_on`]). A node of an earlier version has none, nor has one on
/// Windows, so the processes are looked at too. `own` is the process that ends for this start.
/// `None`: `slug` is a service without an identity folder, or `own` still has the lock. `Err` tells
/// the user what is the matter.
pub fn alone(
    slug: &str,
    program: &Path,
    args: &[String],
    env: &[String],
    own: Option<u32>,
) -> Result<Option<Alone>, String> {
    if slug != MYSTERIUM {
        return Ok(None);
    }
    let os = TargetOs::current();
    let (folder, lock) = lock_folder(&folder_of_a_start(args, env)?)?;
    let used = |who: &str| Err(texts::identity_in_use(who, &folder));
    let processes = OsProcessTable::new();
    if let Some(pid) = other_node(&processes, os, program, Some(&folder), own)? {
        return used(&pid.to_string());
    }
    if lock.is_some() {
        return Ok(lock);
    }
    let holders = process_probe::processes_with_open_file(&folder.join(LOCK_FILE));
    // The start itself asks again without `own`, so nothing is lost when nobody can say who.
    let is_its_own = |own| cfg!(unix) && (holders.is_empty() || holders.contains(&own));
    if own.is_some_and(is_its_own) {
        return Ok(None);
    }
    match holders.iter().find_map(|&pid| left_over(&processes, pid)) {
        Some(who) => Err(texts::identity_is_held(&who, &folder)),
        None => used("CashPilotClub"),
    }
}

/// `Err` tells the user why nobody can say it. The arguments that this app saves name no folder,
/// and with others nobody knows which settings the node reads.
fn folder_of_a_start(args: &[String], env: &[String]) -> Result<PathBuf, String> {
    let unknown = || Err(UNKNOWN_FOLDER.to_owned());
    if names_a_folder(args) {
        return unknown();
    }
    let mut home = own_home();
    home.extend(
        env.iter()
            .filter_map(|var| var.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    folder_of(None, &home, TargetOs::current()).or_else(|settings| match settings {
        Some(file) => Err(texts::identity_is_unclear(&file)),
        None => unknown(),
    })
}

/// Names and numbers of the programs that have the lock of this node's identity and are no
/// CashPilot. After its end these are, as a rule, programs that the node started. It is no proof:
/// every program of this account can open the file.
pub fn who_has_the_lock(slug: &str, args: &[String], env: &[String]) -> Vec<String> {
    let folder = match slug {
        MYSTERIUM => folder_of_a_start(args, env).ok(),
        _ => None,
    };
    let Some(folder) = folder else {
        return Vec::new();
    };
    let processes = OsProcessTable::new();
    process_probe::processes_with_open_file(&folder.join(LOCK_FILE))
        .into_iter()
        .filter_map(|pid| left_over(&processes, pid))
        .collect()
}

/// The name and the number of a process that has the lock of a node and is no CashPilot: a child
/// that the node left behind.
fn left_over(processes: &dyn ProcessTable, pid: u32) -> Option<String> {
    let exe = match processes.look(pid) {
        ProcProbe::Alive(id) => id.exe_path,
        ProcProbe::Unreadable { exe_path, .. } => exe_path.or_else(|| processes.called_as(pid))?,
        ProcProbe::Gone => return None,
    };
    let own = std::env::current_exe().ok()?.display().to_string();
    let name = path_basename(&exe);
    (name != path_basename(&own)).then(|| format!("{name} ({pid})"))
}

/// The real place of the folder, and its lock. `None`: another start has it now.
fn lock_folder(folder: &Path) -> Result<(PathBuf, Option<Alone>), String> {
    let failed = |path: &Path, e: std::io::Error| {
        let path = path.display();
        format!("the lock of the identity folder cannot be taken: {path}: {e}")
    };
    let mut make = fs::DirBuilder::new();
    make.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    let real = make.create(folder).and_then(|()| fs::canonicalize(folder));
    let folder = as_programs_take_it(real.map_err(|e| failed(folder, e))?);
    let Some(text) = folder.to_str().map(str::to_owned) else {
        return Err(UNKNOWN_FOLDER.to_owned());
    };
    let file = folder.join(LOCK_FILE);
    let lock = open_regular_lock_file(&file, true).map_err(|e| failed(&file, e))?;
    match lock.try_lock() {
        Ok(()) => {
            let alone = Alone { lock, folder: text };
            Ok((folder, Some(alone)))
        }
        Err(fs::TryLockError::WouldBlock) => Ok((folder, None)),
        Err(fs::TryLockError::Error(e)) => Err(failed(&file, e)),
    }
}

/// Windows writes a real path as `\\?\C:\...` or `\\?\UNC\server\...`, and many programs do not take
/// that form.
fn as_programs_take_it(real: PathBuf) -> PathBuf {
    let Some(text) = real.to_str().and_then(|text| text.strip_prefix(r"\\?\")) else {
        return real;
    };
    match text.strip_prefix(r"UNC\") {
        Some(share) => PathBuf::from(format!(r"\\{share}")),
        None => PathBuf::from(text),
    }
}

/// The folder that the node uses: the one in its arguments, else the one in its settings, else the
/// one in the home folder. `Err`: nobody can say, maybe because of the settings in this file.
fn folder_of(
    argument: Option<&str>,
    env: &BTreeMap<String, String>,
    os: TargetOs,
) -> Result<PathBuf, Option<PathBuf>> {
    if let Some(folder) = argument {
        let path = PathBuf::from(folder);
        return path.is_absolute().then_some(path).ok_or(None);
    }
    let usual = home_of(env, os).ok_or(None)?.join(NODE_FOLDER);
    let file = usual.join(NODE_SETTINGS);
    let named = match read_regular_file_nonblocking(&file) {
        Ok(text) => folder_in_the_settings(&text),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    };
    match named {
        Ok(named) => Ok(named.unwrap_or(usual)),
        Err(()) => Err(Some(file)),
    }
}

/// The `data-dir` in the settings of a node, as the node reads it: by this very name, and outside
/// every section. `Err`: the settings are damaged, or it is no full path.
fn folder_in_the_settings(text: &str) -> Result<Option<PathBuf>, ()> {
    let settings: toml::Table = text.parse().map_err(|_| ())?;
    match settings.get("data-dir") {
        None => Ok(None),
        Some(toml::Value::String(folder)) if Path::new(folder).is_absolute() => {
            Ok(Some(PathBuf::from(folder)))
        }
        Some(_) => Err(()),
    }
}

fn is_one_folder(a: &Path, b: &Path, os: TargetOs) -> bool {
    let real = |path: &Path| fs::canonicalize(path).ok();
    match (real(a), real(b)) {
        (Some(a), Some(b)) => a == b,
        _ => same_path(&a.display().to_string(), &b.display().to_string(), os),
    }
}

/// Before using a restored copy, exclude native nodes even in other folders.
pub fn native_mystnodes_stopped() -> bool {
    let os = TargetOs::current();
    matches!(
        other_node(
            &OsProcessTable::new(),
            os,
            &place_of_the_program(os),
            None,
            None
        ),
        Ok(None)
    )
}

fn other_node(
    processes: &dyn ProcessTable,
    os: TargetOs,
    program: &Path,
    folder: Option<&Path>,
    own: Option<u32>,
) -> Result<Option<u32>, String> {
    let names = [
        place_of_the_program(os).display().to_string(),
        program.display().to_string(),
    ];
    let is_node = |exe: &str| is_name_of(os, &names, path_basename(exe));
    let has_it = |id: &ProcIdentity| {
        // A restored copy can have the same identity in a different folder.
        let Some(folder) = folder else { return true };
        // Nobody knows which settings such a node reads, and they can name any data folder. One that
        // its arguments name wins over them.
        if !id.argv_known || (id.settings_dir_named && id.data_dir.is_none()) {
            return true;
        }
        // Windows does not show the environment of another program. There every program of an
        // account has the same home folder from the system.
        let home = match (id.env_known, os) {
            (true, _) => id.env_vars.clone(),
            (false, TargetOs::Windows) => own_home(),
            (false, _) => BTreeMap::new(),
        };
        let its = folder_of(id.data_dir.as_deref(), &home, os);
        its.map_or(true, |its| is_one_folder(&its, folder, os))
    };
    let pids = processes
        .list_pids()
        .map_err(|e| format!("cannot list the running programs: {e}"))?;
    for pid in pids {
        if own == Some(pid) || pid == std::process::id() {
            continue;
        }
        let mut found = processes.look(pid);
        // One that starts or ends right now can be read a moment later, or it is gone.
        let unclear = match &found {
            ProcProbe::Alive(id) => is_node(&id.exe_path) && has_it(id),
            ProcProbe::Unreadable { .. } => true,
            ProcProbe::Gone => false,
        };
        if unclear && may_be_a_node(processes, pid, &found, &is_node) {
            found = processes.probe_alone(pid);
        }
        let has_it = match &found {
            ProcProbe::Alive(id) => is_node(&id.exe_path) && has_it(id),
            ProcProbe::Unreadable { .. } => may_be_a_node(processes, pid, &found, &is_node),
            ProcProbe::Gone => false,
        };
        if has_it && !processes.is_of_another_account(pid) {
            return Ok(Some(pid));
        }
    }
    Ok(None)
}

/// By its name, which the system tells also of a process that cannot be read.
fn may_be_a_node(
    processes: &dyn ProcessTable,
    pid: u32,
    found: &ProcProbe,
    is_node: &dyn Fn(&str) -> bool,
) -> bool {
    match found {
        ProcProbe::Alive(id) => is_node(&id.exe_path),
        ProcProbe::Unreadable {
            exe_path: Some(exe),
            ..
        } => is_node(exe),
        ProcProbe::Unreadable { exe_path: None, .. } => {
            processes.called_as(pid).is_some_and(|name| is_node(&name))
        }
        ProcProbe::Gone => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_probe::extract_process_data_dir;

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

    /// Everything that a node can be asked, and whether another one may start beside it.
    struct OneProcess(ProcProbe, bool);

    impl ProcessTable for OneProcess {
        fn list_pids(&self) -> Result<Vec<u32>, String> {
            Ok(vec![7])
        }
        fn probe(&self, _: u32) -> ProcProbe {
            self.0.clone()
        }
        fn signal(&self, _: u32, _: StopSignal) -> Result<(), String> {
            panic!("it only looks")
        }
        fn is_of_another_account(&self, _: u32) -> bool {
            self.1
        }
    }

    #[test]
    fn a_node_that_may_have_the_same_identity_is_found() {
        let place = tempfile::tempdir().unwrap();
        let [home, other, set, away, unclear] =
            ["home", "other", "set", "away", "unclear"].map(|name| {
                let home = place.path().join(name);
                fs::create_dir_all(home.join(NODE_FOLDER)).unwrap();
                home
            });
        names_the_folder(&set, &home.join(NODE_FOLDER));
        names_the_folder(&away, &place.path().join("elsewhere"));
        names_the_folder(&unclear, Path::new("elsewhere"));
        let os = TargetOs::current();
        let of =
            |home: &Path| BTreeMap::from([(home_variable(os).into(), home.display().to_string())]);
        let text = |path: PathBuf| Some(path.display().to_string());
        let folder = folder_of(None, &of(&home), os).unwrap();
        let program = place.path().join(place_of_the_program(os));
        let node = ProcIdentity {
            exe_path: "/elsewhere/bin/myst".to_owned() + std::env::consts::EXE_SUFFIX,
            start_time_ms: 1,
            role: crate::process_probe::ObservedProcessRole::Other,
            argv_known: true,
            data_dir: None,
            settings_dir_named: false,
            env_known: true,
            env_vars: of(&home),
        };
        let with = |change: &dyn Fn(&mut ProcIdentity)| {
            let mut node = node.clone();
            change(&mut node);
            ProcProbe::Alive(node)
        };
        let unread = |exe: Option<&str>| ProcProbe::Unreadable {
            exe_path: exe.map(str::to_owned),
            start_time_ms: None,
            reason: "no".to_owned(),
        };
        let other_home = OneProcess(with(&|n| n.env_vars = of(&other)), false);
        // A Docker restore can copy the identity from any home.
        assert_eq!(
            other_node(&other_home, os, &program, None, None),
            Ok(Some(7))
        );
        let name = "myst".to_owned() + std::env::consts::EXE_SUFFIX;
        for (what, process, wanted) in [
            ("the same home", with(&|_| {}), true),
            ("another home", with(&|n| n.env_vars = of(&other)), false),
            (
                "the same folder named",
                with(&|n| {
                    n.env_vars = of(&other);
                    n.data_dir = text(home.join(NODE_FOLDER));
                }),
                true,
            ),
            (
                "another folder named",
                with(&|n| n.data_dir = text(other.clone())),
                false,
            ),
            (
                "a folder that depends",
                with(&|n| n.data_dir = Some("here".into())),
                true,
            ),
            (
                "settings in another folder",
                with(&|n| {
                    n.settings_dir_named = true;
                    n.env_vars = of(&other);
                }),
                true,
            ),
            (
                "another folder named beside such settings",
                with(&|n| {
                    n.settings_dir_named = true;
                    n.data_dir = text(other.clone());
                }),
                false,
            ),
            (
                "unread arguments",
                with(&|n| {
                    n.argv_known = false;
                    n.env_vars = of(&other);
                }),
                true,
            ),
            (
                "the same folder in its settings",
                with(&|n| n.env_vars = of(&set)),
                true,
            ),
            (
                "another folder in its settings",
                with(&|n| n.env_vars = of(&away)),
                false,
            ),
            (
                "settings that are not clear",
                with(&|n| n.env_vars = of(&unclear)),
                true,
            ),
            (
                "another program",
                with(&|n| n.exe_path = "/bin/other".into()),
                false,
            ),
            ("only its name is known", unread(Some(&name)), true),
            ("another name", unread(Some("other")), false),
            ("nothing is known", unread(None), false),
            ("it has ended", ProcProbe::Gone, false),
        ] {
            let found = |process, stranger, own| {
                other_node(
                    &OneProcess(process, stranger),
                    os,
                    &program,
                    Some(&folder),
                    own,
                )
            };
            let answer = wanted.then_some(7);
            assert_eq!(found(process.clone(), false, None), Ok(answer), "{what}");
            assert_eq!(found(process.clone(), true, None), Ok(None), "{what}");
            assert_eq!(found(process, false, Some(7)), Ok(None), "{what}");
        }
        // Linux and macOS tell the home of a process, and a doubt counts.
        let hidden = with(&|n| {
            n.env_known = false;
            n.env_vars.clear();
        });
        let found = other_node(
            &OneProcess(hidden, false),
            os,
            &program,
            Some(&folder),
            None,
        );
        assert!(cfg!(windows) || found == Ok(Some(7)), "{found:?}");
    }

    /// As the node takes the option: with one or two dashes, and the folder behind `=` or after it.
    #[test]
    fn a_folder_of_settings_is_seen_in_the_arguments() {
        for (args, named) in [
            (vec!["myst", "--config-dir=/a", "service"], true),
            (vec!["myst", "--config-dir", "/a", "service"], true),
            (vec!["myst", "-config-dir=/a"], true),
            (vec!["myst", "service"], false),
            (vec!["myst", "--config-directory=/a"], false),
            (vec!["--config-dir=/a"], false),
            (vec!["myst", "config-dir"], false),
            (vec!["myst", "--", "--config-dir=/a"], false),
        ] {
            assert_eq!(
                process_probe::names_a_settings_folder(&args),
                named,
                "{args:?}"
            );
        }
    }

    /// The system tells it of a process that runs, with the option and without.
    #[test]
    fn a_folder_of_settings_is_seen_in_a_process() {
        for option in ["--config-dir=/a", "--log-dir=/a"] {
            // Both wait for their input, and take the option as a word of no meaning.
            let mut cmd = match TargetOs::current() {
                TargetOs::Windows => std::process::Command::new("cmd.exe"),
                _ => std::process::Command::new("/bin/sh"),
            };
            match TargetOs::current() {
                TargetOs::Windows => cmd.args(["/K", "rem", option]),
                _ => cmd.args(["-c", "read x; exit 0", "sh", option]),
            };
            cmd.stdin(std::process::Stdio::piped());
            let mut child = cmd.stdout(std::process::Stdio::null()).spawn().unwrap();
            let seen = (0..200).find_map(|_| {
                std::thread::sleep(std::time::Duration::from_millis(20));
                match OsProcessTable::new().probe(child.id()) {
                    ProcProbe::Alive(id) if id.argv_known => Some(id.settings_dir_named),
                    _ => None,
                }
            });
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(seen, Some(option.starts_with("--config-dir")), "{option}");
        }
    }

    /// Two copies of the app start their node at the same moment, and none is there yet.
    #[test]
    fn two_starts_with_one_identity_do_not_meet() {
        let home = tempfile::tempdir().unwrap();
        let variable = home_variable(TargetOs::current());
        let env = [format!("{variable}={}", home.path().display())];
        let start =
            |slug: &str| alone(slug, Path::new("/a/native/mysterium/myst"), &[], &env, None);
        let first = start(MYSTERIUM).unwrap();
        assert!(first.is_some());
        let why = start(MYSTERIUM).unwrap_err();
        assert!(why.contains("same identity"), "{why}");
        assert!(start("other").unwrap().is_none());
        drop(first);
        // A program that another test starts right now has a copy of the lock for a moment.
        let again = (0..200).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            start(MYSTERIUM).ok()
        });
        assert!(again.unwrap().is_some());
    }

    fn names_the_folder(home: &Path, folder: &Path) {
        let settings = home.join(NODE_FOLDER).join(NODE_SETTINGS);
        let text = format!("data-dir = '{}'\n", folder.display());
        fs::write(settings, text).unwrap();
    }

    /// Two homes whose settings, or whose arguments, lead to one folder have one identity.
    #[test]
    fn the_folder_that_the_node_really_uses_is_locked() {
        let place = tempfile::tempdir().unwrap();
        let shared = place.path().join("shared");
        fs::create_dir(&shared).unwrap();
        let [one, two, plain, unclear] = ["one", "two", "plain", "unclear"].map(|name| {
            let home = place.path().join(name);
            fs::create_dir_all(home.join(NODE_FOLDER)).unwrap();
            home
        });
        names_the_folder(&one, &shared);
        names_the_folder(&two, &place.path().join("two").join("..").join("shared"));
        names_the_folder(&unclear, Path::new("shared"));
        let start = |home: &Path, args: &[String]| {
            let variable = home_variable(TargetOs::current());
            let env = [format!("{variable}={}", home.display())];
            let program = Path::new("/a/native/mysterium/myst");
            alone(MYSTERIUM, program, args, &env, None)
        };
        let first = start(&one, &[]).unwrap();
        assert!(first.is_some());
        let why = start(&two, &[]).unwrap_err();
        assert!(why.contains("same identity"), "{why}");
        assert!(start(&plain, &[]).unwrap().is_some());
        let why = start(&unclear, &[]).unwrap_err();
        let file = unclear.join(NODE_FOLDER).join(NODE_SETTINGS);
        assert!(why.contains(&file.display().to_string()), "{why}");
        // Nobody knows which settings such a node reads.
        for flag in ["--config-dir", "-config-dir", "--data-dir"] {
            for args in [
                vec![format!("{flag}={}", shared.display())],
                vec![flag.to_owned(), shared.display().to_string()],
            ] {
                let why = start(&plain, &args).expect_err(flag);
                assert!(why.contains("not known"), "{why}");
            }
        }
    }

    /// The settings can change after the folder was locked, and the node reads them when it starts.
    /// So its arguments name the locked folder, and they win.
    #[test]
    fn the_node_is_told_the_locked_folder() {
        let place = tempfile::tempdir().unwrap();
        let home = place.path().join("home");
        fs::create_dir_all(home.join(NODE_FOLDER)).unwrap();
        let folder = place.path().join("a node");
        names_the_folder(&home, &home.join("..").join("a node"));
        let env = [format!(
            "{}={}",
            home_variable(TargetOs::current()),
            home.display()
        )];
        let saved = ["--log-level=info", "service"].map(str::to_owned);
        let program = Path::new("/a/native/mysterium/myst");
        let alone = alone(MYSTERIUM, program, &saved, &env, None);
        let args = alone.unwrap().unwrap().arguments(&saved);
        assert_eq!(args[1..], saved);
        let argv = [&["myst".to_owned()], args.as_slice()].concat();
        let told = extract_process_data_dir(&argv).unwrap();
        assert!(!told.starts_with(r"\\?\") && !told.contains(".."), "{told}");
        let same = |path: &Path| fs::canonicalize(path).unwrap();
        assert_eq!(same(Path::new(&told)), same(&folder));
        assert!(folder.join(LOCK_FILE).exists());
    }

    /// A link leads to a folder whose name is no text. The node would get another name, and make a
    /// new identity there. macOS has no such names.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_without_an_exact_name_starts_no_node() {
        use std::os::unix::ffi::OsStrExt;
        let place = tempfile::tempdir().unwrap();
        let real = place.path().join(std::ffi::OsStr::from_bytes(b"node-\xff"));
        fs::create_dir(&real).unwrap();
        let home = place.path().join("home");
        fs::create_dir(&home).unwrap();
        std::os::unix::fs::symlink(&real, home.join(NODE_FOLDER)).unwrap();
        let env = [format!("HOME={}", home.display())];
        let program = Path::new("/a/native/mysterium/myst");
        let why = alone(MYSTERIUM, program, &[], &env, None).unwrap_err();
        assert_eq!(why, UNKNOWN_FOLDER);
        assert_eq!(fs::read_dir(&real).unwrap().count(), 0, "it was locked");
    }

    /// Something else has the name of the lock. The start is refused, and does not wait for it.
    #[cfg(unix)]
    #[test]
    #[allow(unsafe_code)]
    fn a_lock_that_is_no_file_is_refused_at_once() {
        use std::os::unix::ffi::OsStrExt;
        let place = tempfile::tempdir().unwrap();
        let pipe = place.path().join(LOCK_FILE);
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a text that ends with a zero, and it lives longer than the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (answer, answers) = std::sync::mpsc::channel();
        let folder = place.path().to_owned();
        std::thread::spawn(move || answer.send(lock_folder(&folder).map(|_| ())));
        let why = answers.recv_timeout(std::time::Duration::from_secs(20));
        let why = why.expect("it waits for the pipe").unwrap_err();
        assert!(why.contains(LOCK_FILE), "{why}");
    }

    #[test]
    fn a_real_path_is_given_as_programs_take_it() {
        for (real, given) in [
            (r"\\?\C:\Users\Me\.mysterium", r"C:\Users\Me\.mysterium"),
            (r"\\?\UNC\box\share\node", r"\\box\share\node"),
            ("/home/me/.mysterium", "/home/me/.mysterium"),
        ] {
            assert_eq!(as_programs_take_it(real.into()), Path::new(given));
        }
    }

    #[test]
    fn the_folder_in_the_settings_is_read_as_the_node_reads_it() {
        let folder = std::env::temp_dir().join("a node");
        let path = folder.display().to_string();
        let escaped = path.replace('\\', r"\\");
        for text in [
            format!("data-dir = '{path}'"),
            format!("data-dir = \"{escaped}\"  # here"),
            format!("# data-dir = 'x'\nother = 1\r\n  \"data-dir\"='{path}'\r\n[ui]\nport = 1"),
            format!(
                "\"data\\u002Ddir\" = \"{}\"",
                escaped.replace(' ', "\\u0020")
            ),
            format!("log-dir = '/x/data-dir/logs'\ndata-dir = '''{path}'''"),
        ] {
            let found = folder_in_the_settings(&text);
            assert_eq!(found, Ok(Some(folder.clone())), "{text}");
        }
        for text in [
            String::new(),
            "other = 1\n[ui]\nport = 2".to_owned(),
            "# data-dir = 'x'".to_owned(),
            "log-dir = '/x/data-dir/logs'".to_owned(),
            format!("note = \"\"\"\ndata-dir = '{escaped}'\n\"\"\""),
            // The node takes none of these for its folder.
            format!("Data-Dir = '{path}'"),
            format!("node.data-dir = '{path}'"),
            format!("[node]\ndata-dir = '{path}'"),
        ] {
            assert_eq!(folder_in_the_settings(&text), Ok(None), "{text}");
        }
        for text in [
            "data-dir = ''".to_owned(),
            "data-dir = 'relative'".to_owned(),
            "data-dir = '~/node'".to_owned(),
            "data-dir = 1".to_owned(),
            format!("data-dir = {path}"),
            format!("data-dir = '{path}' x"),
            format!("data-dir = '{path}"),
            format!("data-dir = '{path}'\ndata-dir = '{path}'"),
            format!("data-dir = '{path}'\nother ="),
            "other =".to_owned(),
        ] {
            assert_eq!(folder_in_the_settings(&text), Err(()), "{text}");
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
