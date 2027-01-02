//! `--uninstall-cleanup [--remove-earners] [--delete-data] [--data-dir <path>]`
//! (§7 #26, M6, Minor 1, Minor 2, matrix rows 26 & 31).
//!
//! Mirrors Go `uninstall.go`:
//! - Stops and removes the background helper only when it is proven to serve this data
//!   folder, or with `--remove-account-helper` (the registration is one per OS account),
//!   and disarms the Windows RunOnce entry.
//! - Removes Docker earner containers only with `--remove-all-desktop-containers`, a
//!   daemon-wide choice: their labels name no data folder, so `--remove-earners` keeps
//!   them and prints the manual command (unreachable Docker is an error with that
//!   command, M6).
//! - Verifies `entry_is_ours` (exe path + process creation time) before signalling any
//!   native earner PID, removes its Windows Firewall rule using Go's exact display name
//!   `CashPilot: block {slug} from private networks ({sha8})`, notes any expected rule that
//!   `netsh` reports as missing, and THEN deletes the native folders (M6).
//! - Validates `safe_data_dir_for_delete` BEFORE deleting keychain secrets or the folder (Minor 1 & 2).
//! - Never removes the Secure VM data folder.

use crate::crypto::{
    NativeRegistry, NativeRegistryEntry, load_native_registry, write_private_atomic,
};
use crate::helper::{HELPER_RUN_RECORD, HelperManager, RegistrationBinding, RunningHelper};
use crate::keychain::{KeychainBackend, KeychainError, delete_all_keychain_secrets};
use crate::lock_wait::HeldLock;
use crate::native_registry::{self, LIST_WAIT};
use crate::paths::{ERASE_MARKER_FILE, TargetOs, safe_data_dir, safe_data_dir_for_delete};
use crate::process_probe::{LiveProcessProbe, PidLiveness};
use crate::service_lock::{LockError, ServiceLock, ServiceLocks, USER_WAIT};
use crate::takeover::{TAKEOVER_LOCK_FILE, lock_file_still_linked, same_path};
use crate::turn::{HELPER_LOCK_FILE, HelperLock, LOCK_FILES, TurnError, WorkTurn};
use crate::vm_roles::{MACVM_ROOT_DIR, WINVM_PRODUCT_DATA_DIR};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(windows)]
pub const MANUAL_DOCKER_REMOVE_CMD: &str = r#"for /f "tokens=*" %i in ('docker ps -aq --filter label^=cashpilot.runtime^=existing-docker') do docker rm -f %i"#;

#[cfg(not(windows))]
pub const MANUAL_DOCKER_REMOVE_CMD: &str =
    "docker rm -f $(docker ps -aq --filter label=cashpilot.runtime=existing-docker)";

/// Where [`MANUAL_DOCKER_REMOVE_CMD`] works: `for /f` is a mistake in PowerShell.
#[cfg(windows)]
const MANUAL_DOCKER_REMOVE_WHERE: &str = " in the Command Prompt";
#[cfg(not(windows))]
const MANUAL_DOCKER_REMOVE_WHERE: &str = "";

/// A worker of the CashPilotClub server uses a network of the same name, and people may put
/// containers of their own on it. Docker removes a network that only stopped containers use,
/// and these do not start again. So the cleanup leaves it, and says so.
const KEPT_DOCKER_NETWORK: &str = "Kept the Docker network cashpilot-isolated and its firewall rules, if this Docker has them: other containers may use them.";

/// Return a manual Docker cleanup command compatible with the target OS's default shell
/// (Windows Command Prompt does not expand `$(...)` and splits unescaped `=` inside `for /f`).
pub const fn manual_docker_remove_cmd_for(os: TargetOs) -> &'static str {
    match os {
        TargetOs::Windows => {
            r#"for /f "tokens=*" %i in ('docker ps -aq --filter label^=cashpilot.runtime^=existing-docker') do docker rm -f %i"#
        }
        TargetOs::MacOs | TargetOs::Linux => {
            "docker rm -f $(docker ps -aq --filter label=cashpilot.runtime=existing-docker)"
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallOptions {
    pub remove_earners: bool,
    pub delete_data: bool,
    /// Also delete the account-wide keychain entries (master key, fleet key, pairings).
    /// They are shared by every data folder of this OS account, so a folder-scoped
    /// `--delete-data` never removes them: another folder may still need the master key.
    pub delete_shared_keychain: bool,
    /// Remove every CashPilot Desktop earner container on the caller's Docker daemon.
    /// The containers carry no data-folder identity (only `cashpilot.runtime=existing-docker`),
    /// so cleanup for one folder cannot tell its containers from another installation's
    /// on the same daemon. `--remove-earners` therefore keeps them; this separate,
    /// daemon-wide choice removes them.
    pub remove_all_desktop_containers: bool,
    /// Stop and remove the background helper even when it is not proven to serve this
    /// data folder. The registration is one per OS account; without this choice,
    /// cleanup leaves a helper that serves another folder, or whose folder it cannot
    /// read, alone.
    pub remove_account_helper: bool,
}

/// The exit code of a cleanup that found another installation in place of the data
/// folder it set out to clean: it stopped, changed nothing in that installation, and
/// must not be run again while that installation is there.
pub const EXIT_REPLACED: u8 = 3;

/// The exit code of `--delete-data` while a window, a background helper or a running takeover has
/// the folder, or while the background helper of another copy is set up to work on it: no data were
/// deleted, and the text says what to do before it is run again.
pub const EXIT_IN_USE: u8 = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallReport {
    pub exit_code: u8,
    pub lines: Vec<String>,
    pub failures: Vec<String>,
    /// Another installation took the data folder's place while cleanup ran (or still
    /// sits where an earlier cleanup found one): exit code [`EXIT_REPLACED`].
    pub replaced: bool,
}

impl UninstallReport {
    /// CashPilot works on the folder, or that cannot be found out: no data go.
    fn stop_because_in_use(mut self, app_dir: &Path, why: impl Into<InUse>) -> Self {
        use crate::handover::texts;
        let cause = match why.into() {
            InUse::ByAnotherCopy(program) => {
                let text = texts::another_copy_uses_the_data(&program);
                self.failures.push(format!("{text}."));
                self.exit_code = EXIT_IN_USE;
                return self;
            }
            InUse::Now(TurnError::Failed(why)) => why,
            InUse::Now(_) => app_dir.display().to_string(),
        };
        let next = texts::close_it_and_uninstall_again();
        self.failures.push(format!("{next} ({cause})."));
        self.exit_code = EXIT_IN_USE;
        self
    }

    /// Stop for good: another installation sits at `app_dir`. The note next to the
    /// folder makes a later cleanup of the same path refuse while it is there.
    fn stop_for_replacement(&mut self, app_dir: &Path, step: &str) {
        self.replaced = true;
        self.failures
            .push(format!("{step}: {}", record_replacement(app_dir)));
    }
}

/// Why the data stay.
enum InUse {
    /// Somebody works on them now, or nobody can say.
    Now(TurnError),
    /// The helper task starts this other program, and that one works on them.
    ByAnotherCopy(String),
}

impl From<TurnError> for InUse {
    fn from(why: TurnError) -> Self {
        Self::Now(why)
    }
}

/// Live OS identity of a PID used by `entry_is_ours` (Go `internal/runtime/native.go:713-723`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub exe_path: String,
    pub create_time_ms: i64,
}

/// Result of probing a PID's live OS identity ("can't tell -> refuse").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessProbe {
    /// Process is alive and both `exe_path` and `create_time_ms` (Unix ms, matching gopsutil) were read.
    Alive(ProcessIdentity),
    /// Process does not exist (exited).
    NotFound,
    /// Process identity could not be fully read (permission denied, OS error, parse error).
    /// When `create_time_ms` is `Some(ct)` (from an unprivileged source like macOS `sysctl`
    /// or Linux `/proc/<pid>/stat`) and differs from the recorded `entry.create_time`,
    /// `check_entry_ownership` can still prove `NotOurs` (Addendum #4).
    Unreadable {
        create_time_ms: Option<i64>,
        reason: String,
    },
}

impl From<LiveProcessProbe> for ProcessProbe {
    fn from(probe: LiveProcessProbe) -> Self {
        match probe {
            LiveProcessProbe::Alive(id) => Self::Alive(ProcessIdentity {
                exe_path: id.exe_path,
                create_time_ms: id.create_time_ms,
            }),
            LiveProcessProbe::NotFound => Self::NotFound,
            LiveProcessProbe::Unreadable {
                create_time_ms,
                reason,
                ..
            } => Self::Unreadable {
                create_time_ms,
                reason,
            },
        }
    }
}

/// Ownership verdict for a native earner entry in `native/state.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryOwnership {
    Ours,
    NotOurs,
    Unknown(String),
}

/// When a process started, in a way that no change of the clock moves: the boot, and the ticks of
/// the kernel since then. Only Linux needs it. There the start time of a process is counted from
/// the boot time, and that moves when the clock is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartMark {
    pub boot_id: String,
    pub start_ticks: i64,
}

impl StartMark {
    /// What this version notes in an entry. An earlier version did not.
    pub fn of_entry(entry: &NativeRegistryEntry) -> Option<Self> {
        let boot_id = entry.extra.get("bootId")?.as_str()?.trim();
        let start_ticks = entry.extra.get("startTicks")?.as_i64()?;
        (!boot_id.is_empty() && start_ticks > 0).then(|| Self {
            boot_id: boot_id.to_owned(),
            start_ticks,
        })
    }

    /// `None`: another system, no such process, or it cannot be read.
    pub fn of_process(pid: i32) -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name of the program is in brackets and can hold anything. The start is field 22.
        let start_ticks = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?;
        Some(Self {
            boot_id: boot_id.trim().to_owned(),
            start_ticks: start_ticks.parse().ok()?,
        })
    }
}

/// Whether a process with another start time than the noted one can still be the noted one: the
/// clock was set. Only on Linux. When the program could be read (`read`), it tells the rest. When
/// it could not, a process of another account is not the noted one.
fn start_time_may_move(pid: i32, read: bool) -> bool {
    #[cfg(target_os = "linux")]
    {
        if read {
            return true;
        }
        use std::os::unix::fs::MetadataExt;
        let own = fs::metadata("/proc/self").map(|meta| meta.uid());
        let other = fs::metadata(format!("/proc/{pid}")).map(|meta| meta.uid());
        // Unknown counts as "it can".
        !matches!((own, other), (Ok(own), Ok(other)) if own != other)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, read);
        false
    }
}

/// Outcome of removing an expected Windows Firewall rule for a native earner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirewallRemoval {
    Removed(String),
    NotFound(String),
}

/// Write `{"found":true}` when Windows Firewall has the rule `$env:CP_FW_RULE`. It uses no
/// PowerShell command such as `New-Object`: for the first one PowerShell may look through every
/// installed module, which can take half a minute.
#[cfg(any(windows, test))]
const FIREWALL_RULE_LOOKUP: &str = "\
    $ErrorActionPreference = 'Stop'\n\
    $ProgressPreference = 'SilentlyContinue'\n\
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)\n\
    $fw = [Activator]::CreateInstance([type]::GetTypeFromProgID('HNetCfg.FwPolicy2'))\n\
    $r = $null\n\
    try {\n\
      $r = $fw.Rules.Item($env:CP_FW_RULE)\n\
    } catch {\n\
      $notFound = $false\n\
      for ($e = $_.Exception; $e; $e = $e.InnerException) {\n\
        if ($e.HResult -eq -2147024894) { $notFound = $true; break }\n\
      }\n\
      if (-not $notFound) { throw }\n\
    }\n\
    $json = if ($null -ne $r) { '{\"found\":true}' } else { '{\"found\":false}' }\n\
    [Console]::Out.Write($json)\n";

/// Structured, locale-independent Windows Firewall removal seam (Finding 6).
/// Queries rule presence via structured JSON (`{"found": true|false}`, matching Go's
/// `HNetCfg.FwPolicy2` COM check) and deletes by exit status — never parses English `netsh` text.
pub fn windows_remove_firewall_via<Q, R>(
    rule_name: &str,
    query_json_fn: Q,
    remove_exit_ok_fn: R,
) -> Result<FirewallRemoval, String>
where
    Q: FnOnce(&str) -> Result<String, String>,
    R: FnOnce(&str) -> Result<bool, String>,
{
    #[derive(serde::Deserialize)]
    struct RuleLookup {
        found: bool,
    }

    let raw = query_json_fn(rule_name)?;
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    let parsed: RuleLookup = serde_json::from_str(trimmed).map_err(|e| {
        format!("could not parse Windows Firewall lookup JSON for {rule_name}: {e}")
    })?;
    if !parsed.found {
        return Ok(FirewallRemoval::NotFound(rule_name.to_owned()));
    }
    if remove_exit_ok_fn(rule_name)? {
        Ok(FirewallRemoval::Removed(rule_name.to_owned()))
    } else {
        Err(format!(
            "failed to remove Windows Firewall rule {rule_name}; elevation (Administrator rights) may be required"
        ))
    }
}

/// Validate that a native earner slug matches `^[a-z0-9-]+$` before using it
/// in any Windows Firewall rule lookup or removal (Addendum #6: prevents PowerShell
/// curly-quote breakout or wildcard expansion).
pub fn is_valid_earner_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Compute Go's exact Windows Firewall rule display name (`internal/runtime/firewall.go:34-37`):
/// `CashPilot: block {slug} from private networks ({sha8})`
/// where `sha8` is the first 4 bytes (8 lowercase hex chars) of `SHA-256(go_to_lower(clean(program)))`.
/// Uses per-rune `char::to_lowercase().next()` so `İ` -> `i` and final `Σ` -> `σ`,
/// matching Go's `strings.ToLower` byte-for-byte (Addendum #3).
pub fn firewall_rule_name(slug: &str, program: &str) -> String {
    let cleaned: String = clean_program_path(program)
        .chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect();
    let digest = Sha256::digest(cleaned.as_bytes());
    let sha8 = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    format!("CashPilot: block {slug} from private networks ({sha8})")
}

/// Lexical path cleaning matching Go's `filepath.Clean` on both Windows and Unix paths.
fn clean_program_path(raw: &str) -> String {
    let is_win = raw.contains('\\')
        || (raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':');
    let sep = if is_win { '\\' } else { '/' };
    let mut prefix = String::new();
    let bytes = raw.as_bytes();
    let is_sep = |b: u8| b == b'\\' || b == b'/';
    let unc =
        if is_win && bytes.len() > 2 && is_sep(bytes[0]) && is_sep(bytes[1]) && !is_sep(bytes[2]) {
            // Go keeps the `\\server\share` volume name of a UNC path whole.
            let mut it = raw[2..].splitn(3, ['\\', '/']);
            match (it.next(), it.next(), it.next()) {
                (Some(server), Some(share), rest) if !server.is_empty() && !share.is_empty() => {
                    Some((server, share, rest))
                }
                _ => None,
            }
        } else {
            None
        };
    let rest = if let Some((server, share, rest)) = unc {
        prefix = format!("\\\\{server}\\{share}");
        match rest {
            Some(rest) => {
                prefix.push('\\');
                rest.trim_start_matches(['\\', '/'])
            }
            None => "",
        }
    } else if is_win
        && raw.len() >= 2
        && raw.as_bytes()[0].is_ascii_alphabetic()
        && raw.as_bytes()[1] == b':'
    {
        prefix.push_str(&raw[..2]);
        let after = &raw[2..];
        if after.starts_with(['\\', '/']) {
            prefix.push('\\');
            after.trim_start_matches(['\\', '/'])
        } else {
            after
        }
    } else if !is_win && raw.starts_with('/') {
        prefix.push('/');
        raw.trim_start_matches('/')
    } else {
        raw
    };

    let mut parts: Vec<&str> = Vec::new();
    for seg in rest.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if !parts.is_empty() && parts.last() != Some(&"..") {
                    parts.pop();
                } else if prefix.is_empty() {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }

    if parts.is_empty() {
        if prefix.is_empty() {
            ".".to_owned()
        } else {
            prefix
        }
    } else {
        let mut out = prefix;
        out.push_str(&parts.join(&sep.to_string()));
        out
    }
}

/// Pluggable hooks for machine-touching uninstall actions so the whole sequence
/// is tested deterministically on every OS.
pub trait UninstallHooks {
    fn disarm_run_once(&self) -> Result<(), String>;
    fn remove_containers(&self) -> Result<Vec<String>, String>;
    fn process_identity(&self, pid: i32) -> ProcessProbe;
    fn process_alive(&self, pid: i32) -> bool;
    /// Tri-state liveness check so denied/failed OS queries are never treated as exited.
    fn process_liveness(&self, pid: i32) -> PidLiveness {
        if self.process_alive(pid) {
            PidLiveness::Alive
        } else {
            PidLiveness::NotFound
        }
    }
    /// See [`StartMark`].
    fn start_mark(&self, _pid: i32) -> Option<StartMark> {
        None
    }
    /// The start time of this process can differ from the noted one although it is the same.
    /// `read`: its program could be read.
    fn start_time_may_move(&self, _pid: i32, _read: bool) -> bool {
        false
    }
    fn stop_native_process(&self, slug: &str, pid: i32) -> Result<(), String>;
    /// Stop a verified native process instance bound to `(exe_path, create_time_ms)`
    /// and wait for exit. Defaults to `stop_native_process` for test doubles.
    fn stop_verified_native_process(
        &self,
        slug: &str,
        pid: i32,
        _exe_path: &str,
        _create_time_ms: i64,
    ) -> Result<(), String> {
        self.stop_native_process(slug, pid)
    }
    fn remove_native_firewall(&self, slug: &str, bin_path: &str)
    -> Result<FirewallRemoval, String>;
    fn remove_dir_all(&self, dir: &Path) -> Result<(), String> {
        if dir.exists() {
            fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn rename_dir(&self, from: &Path, to: &Path) -> Result<(), String> {
        fs::rename(from, to)
            .map_err(|e| format!("cannot rename {} to {}: {e}", from.display(), to.display()))
    }
    fn secure_vm_dir(&self) -> Option<PathBuf> {
        None
    }
    /// Test seam: runs just before native earners are removed. Does nothing by default.
    fn before_native_removal(&self) {}
    /// Write the erase marker (`crate::crypto::write_private_atomic_report_published`):
    /// on error, `true` means the marker is already visible. A test seam for a failed
    /// folder sync after the rename.
    fn write_erase_marker(&self, path: &Path, data: &[u8]) -> Result<(), (bool, std::io::Error)> {
        crate::crypto::write_private_atomic_report_published(path, data)
    }
    /// How long cleanup waits for a running takeover to release `.takeover.lock`.
    fn installation_lock_wait(&self) -> std::time::Duration {
        std::time::Duration::from_secs(30)
    }
    /// How long cleanup waits for other changes of native earners, all earners together.
    fn service_lock_wait(&self) -> std::time::Duration {
        USER_WAIT
    }
    /// Tell the user something now, while cleanup still runs, not in the report at its end.
    fn say_now(&self, _line: &str) {}
    fn user_home(&self) -> Option<PathBuf> {
        user_home_dir()
    }
}

/// Read the user's home directory, preferring `USERPROFILE` on Windows (Minor 2).
pub fn user_home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    }
}

/// A start of the service was under way when the entry was written, and nobody has confirmed the
/// process yet. It may run without a number in the list, so it never counts as gone.
pub fn may_be_starting(entry: &NativeRegistryEntry) -> bool {
    use serde_json::Value;
    let noted = entry.extra.get("starting");
    !matches!(noted, None | Some(Value::Null | Value::Bool(false)))
}

/// Whether a live process is the one that an entry of the list is about, by its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Started {
    AsNoted,
    AtAnotherTime,
    /// The time differs, but the clock may have been set since.
    Unclear,
}

/// Go's `entryIsOurs` check (`internal/runtime/native.go:713-723`) with fail-closed
/// "can't tell -> refuse" semantics:
/// - `pid <= 0` -> `NotOurs`.
/// - Neither `exePath` nor `createTime` recorded (legacy registry):
///   - confirmed absent (`PidLiveness::NotFound`) -> `NotOurs` (eligible for cleanup);
///   - live or indeterminate (`PidLiveness::Alive` / `PidLiveness::Unknown`) -> `Unknown`
///     (never signals a live PID without verifiable identity).
/// - `ProcessProbe::Alive(live)` -> `Ours` iff BOTH the program and the start are the noted ones.
///   With a [`StartMark`] in the entry and of the process, the marks tell the start. Otherwise the
///   start time does, and where the clock moves that time another one is `Unknown`.
/// - `ProcessProbe::NotFound` -> `NotOurs` (already exited).
/// - `ProcessProbe::Unreadable(reason)` -> `Unknown(reason)` (uninstall MUST fail and keep folder + `state.json`).
pub fn check_entry_ownership(
    entry: &NativeRegistryEntry,
    hooks: &dyn UninstallHooks,
) -> EntryOwnership {
    if may_be_starting(entry) {
        return EntryOwnership::Unknown("a start of it was not confirmed".to_owned());
    }
    let started =
        |live: i64, read: bool| match (StartMark::of_entry(entry), hooks.start_mark(entry.pid)) {
            (Some(noted), Some(now)) if noted == now => Started::AsNoted,
            (Some(_), Some(_)) => Started::AtAnotherTime,
            _ => match started_by_the_clock(entry, live) {
                Started::AtAnotherTime if hooks.start_time_may_move(entry.pid, read) => {
                    Started::Unclear
                }
                by_the_clock => by_the_clock,
            },
        };
    ownership(
        entry,
        &|pid| hooks.process_identity(pid),
        &|pid| hooks.process_liveness(pid),
        &started,
    )
}

/// The rule of [`check_entry_ownership`] with the start time alone. The app uses it too, before
/// it ends a process that is not its own child.
pub fn entry_ownership(
    entry: &NativeRegistryEntry,
    identity: &dyn Fn(i32) -> ProcessProbe,
    liveness: &dyn Fn(i32) -> PidLiveness,
) -> EntryOwnership {
    ownership(entry, identity, liveness, &|live, _| {
        started_by_the_clock(entry, live)
    })
}

fn started_by_the_clock(entry: &NativeRegistryEntry, live: i64) -> Started {
    if live == entry.create_time {
        Started::AsNoted
    } else {
        Started::AtAnotherTime
    }
}

fn ownership(
    entry: &NativeRegistryEntry,
    identity: &dyn Fn(i32) -> ProcessProbe,
    liveness: &dyn Fn(i32) -> PidLiveness,
    started: &dyn Fn(i64, bool) -> Started,
) -> EntryOwnership {
    if entry.pid <= 0 {
        return EntryOwnership::NotOurs;
    }
    if entry.exe_path.is_empty() && entry.create_time == 0 {
        return match liveness(entry.pid) {
            PidLiveness::NotFound => EntryOwnership::NotOurs,
            PidLiveness::Alive => EntryOwnership::Unknown(format!(
                "legacy entry for pid {} omits exePath and createTime; refusing to signal unverified live process",
                entry.pid
            )),
            PidLiveness::Unknown(reason) => EntryOwnership::Unknown(reason),
        };
    }
    let unclear = || {
        EntryOwnership::Unknown(format!(
            "pid {} may be the noted process: its start time differs, and the clock may have been set since",
            entry.pid
        ))
    };
    match identity(entry.pid) {
        ProcessProbe::Alive(live) => {
            // Only a recorded field that differs proves the PID is someone else's. A
            // matching field with the other one missing cannot prove ownership either.
            let exe_differs = !entry.exe_path.is_empty() && live.exe_path != entry.exe_path;
            let start = (entry.create_time != 0).then(|| started(live.create_time_ms, true));
            match start {
                Some(Started::AtAnotherTime) => EntryOwnership::NotOurs,
                Some(Started::AsNoted) if exe_differs => EntryOwnership::Unknown(format!(
                    "pid {} kept creation time {} but changed executable from {} to {}; refusing to signal or remove native state",
                    entry.pid, entry.create_time, entry.exe_path, live.exe_path
                )),
                _ if exe_differs => EntryOwnership::NotOurs,
                Some(Started::Unclear) => unclear(),
                Some(Started::AsNoted) if !entry.exe_path.is_empty() => EntryOwnership::Ours,
                _ => EntryOwnership::Unknown(format!(
                    "entry for pid {} records only part of its identity; refusing to signal a process that may be ours",
                    entry.pid
                )),
            }
        }
        ProcessProbe::NotFound => EntryOwnership::NotOurs,
        ProcessProbe::Unreadable {
            create_time_ms: Some(live),
            reason,
        } if entry.create_time != 0 => match started(live, false) {
            Started::AtAnotherTime => EntryOwnership::NotOurs,
            Started::Unclear => unclear(),
            Started::AsNoted => EntryOwnership::Unknown(reason),
        },
        ProcessProbe::Unreadable { reason, .. } => EntryOwnership::Unknown(reason),
    }
}

pub fn entry_is_ours(entry: &NativeRegistryEntry, hooks: &dyn UninstallHooks) -> bool {
    matches!(check_entry_ownership(entry, hooks), EntryOwnership::Ours)
}

/// Delete the `!CashPilotResumeSetup` RunOnce value through the registry API, so an
/// absent value is recognised by its error code (`ERROR_FILE_NOT_FOUND`) in every
/// display language, and access-denied stays an error.
#[cfg(target_os = "windows")]
fn disarm_run_once_windows() -> Result<(), String> {
    delete_current_user_value(
        r"Software\Microsoft\Windows\CurrentVersion\RunOnce",
        "!CashPilotResumeSetup",
    )
    .map_err(|other| format!("could not remove the RunOnce resume entry (Windows error {other})"))
}

/// Delete one value under `HKEY_CURRENT_USER\<subkey>`. An absent value is success;
/// any other failure returns its Windows error code.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub fn delete_current_user_value(subkey: &str, value: &str) -> Result<(), u32> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyValueW};
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let key = wide(subkey);
    let value = wide(value);
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive the call.
    let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) };
    match rc {
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
        other => Err(other),
    }
}

/// How long Docker may take to list and remove the containers, both together, and Windows to look
/// for or remove one firewall rule. One that hangs would keep the uninstaller open for ever.
const COMMAND_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

fn remove_containers_with(
    docker: &std::ffi::OsStr,
    limit: std::time::Duration,
) -> Result<Vec<String>, String> {
    let deadline = std::time::Instant::now() + limit;
    let run = |cmd: std::process::Command, what: &str| {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        crate::helper::run_command_with_timeout(cmd, left, what)
    };
    let mut cmd = std::process::Command::new(docker);
    cmd.args([
        "ps",
        "-aq",
        "--filter",
        "label=cashpilot.runtime=existing-docker",
    ]);
    let list = run(cmd, "docker ps").map_err(|e| {
        format!(
            "Docker is unreachable ({e}); remove containers manually{MANUAL_DOCKER_REMOVE_WHERE} with: {MANUAL_DOCKER_REMOVE_CMD}"
        )
    })?;
    if !list.status.success() {
        let stderr = String::from_utf8_lossy(&list.stderr).trim().to_owned();
        return Err(format!(
            "Docker is unreachable ({stderr}); remove containers manually{MANUAL_DOCKER_REMOVE_WHERE} with: {MANUAL_DOCKER_REMOVE_CMD}"
        ));
    }
    let ids: Vec<String> = String::from_utf8_lossy(&list.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut cmd = std::process::Command::new(docker);
    cmd.args(["rm", "-f"]);
    for id in &ids {
        cmd.arg(id);
    }
    let out = run(cmd, "docker rm").map_err(|e| {
        format!(
            "failed to remove Docker containers ({e}); run manually{MANUAL_DOCKER_REMOVE_WHERE}: {MANUAL_DOCKER_REMOVE_CMD}"
        )
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!(
            "failed to remove Docker containers ({stderr}); run manually{MANUAL_DOCKER_REMOVE_WHERE}: {MANUAL_DOCKER_REMOVE_CMD}"
        ));
    }
    Ok(ids)
}

/// Default live hooks for `--uninstall-cleanup`.
pub struct LiveUninstallHooks;

impl UninstallHooks for LiveUninstallHooks {
    fn start_mark(&self, pid: i32) -> Option<StartMark> {
        StartMark::of_process(pid)
    }

    fn start_time_may_move(&self, pid: i32, read: bool) -> bool {
        start_time_may_move(pid, read)
    }

    fn say_now(&self, line: &str) {
        let mut out = std::io::stdout().lock();
        // Nobody may be reading, which is no reason to stop half way.
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    }

    fn disarm_run_once(&self) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            disarm_run_once_windows()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(())
        }
    }

    fn remove_containers(&self) -> Result<Vec<String>, String> {
        remove_containers_with("docker".as_ref(), COMMAND_LIMIT)
    }

    fn process_identity(&self, pid: i32) -> ProcessProbe {
        crate::process_probe::probe_pid(pid).into()
    }

    fn process_alive(&self, pid: i32) -> bool {
        crate::process_probe::is_pid_alive(pid)
    }

    fn process_liveness(&self, pid: i32) -> PidLiveness {
        crate::process_probe::check_pid_liveness(pid)
    }

    fn stop_native_process(&self, _slug: &str, pid: i32) -> Result<(), String> {
        if pid <= 0 {
            return Ok(());
        }
        #[cfg(unix)]
        #[allow(unsafe_code)]
        {
            let rc = unsafe { libc::kill(pid, libc::SIGTERM) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ESRCH) {
                    return Ok(());
                }
                return Err(format!("failed to stop pid {pid}: {err}"));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if matches!(
                    crate::process_probe::check_pid_liveness(pid),
                    PidLiveness::NotFound
                ) {
                    return Ok(());
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err(format!(
                        "native process pid {pid} did not exit within 5s after SIGTERM"
                    ));
                }
                std::thread::sleep(
                    std::time::Duration::from_millis(25)
                        .min(deadline.saturating_duration_since(now)),
                );
            }
        }
        #[cfg(windows)]
        {
            let out = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/F"])
                .output()
                .map_err(|e| format!("failed to run taskkill for pid {pid}: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                if !stderr.contains("not found") {
                    return Err(format!("taskkill pid {pid} failed: {}", stderr.trim()));
                }
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Ok(())
        }
    }

    fn stop_verified_native_process(
        &self,
        _slug: &str,
        pid: i32,
        exe_path: &str,
        create_time_ms: i64,
    ) -> Result<(), String> {
        crate::process_probe::stop_verified_pid(
            pid,
            exe_path,
            create_time_ms,
            std::time::Duration::from_secs(5),
        )
    }

    fn remove_native_firewall(
        &self,
        slug: &str,
        bin_path: &str,
    ) -> Result<FirewallRemoval, String> {
        if !is_valid_earner_slug(slug) {
            return Err(format!(
                "refusing invalid native earner slug {slug:?} for Windows Firewall removal"
            ));
        }
        let rule_name = firewall_rule_name(slug, bin_path);
        #[cfg(windows)]
        {
            windows_remove_firewall_via(
                &rule_name,
                |name| {
                    // Addendum #5 & #6: pass rule name via `$env:CP_FW_RULE` (no quoting breakout),
                    // treat ONLY HRESULT 0x80070002 (-2147024894) as NotFound, and rethrow all other errors.
                    run_powershell_utf8(FIREWALL_RULE_LOOKUP, &[("CP_FW_RULE", name)])
                },
                |name| {
                    // Exact `-eq $env:CP_FW_RULE` filter avoids PowerShell wildcard expansion in `-DisplayName`.
                    // N5: Verify via HNetCfg.FwPolicy2 COM lookup that the rule is actually gone before
                    // returning exit 0 (never report Removed if the rule still exists).
                    let script = "$ErrorActionPreference = 'Stop'\n\
                         $ProgressPreference = 'SilentlyContinue'\n\
                         $rules = Get-NetFirewallRule -ErrorAction Stop | Where-Object { $_.DisplayName -eq $env:CP_FW_RULE }\n\
                         if ($rules) { $rules | Remove-NetFirewallRule -ErrorAction Stop }\n\
                         $fw = New-Object -ComObject HNetCfg.FwPolicy2\n\
                         $stillThere = $true\n\
                         try {\n\
                           $null = $fw.Rules.Item($env:CP_FW_RULE)\n\
                         } catch {\n\
                           $notFound = $false\n\
                           for ($e = $_.Exception; $e; $e = $e.InnerException) {\n\
                             if ($e.HResult -eq -2147024894) { $notFound = $true; break }\n\
                           }\n\
                           if ($notFound) { $stillThere = $false } else { throw }\n\
                         }\n\
                         if ($stillThere) { throw 'firewall rule still present after removal' }\n";
                    run_powershell_status(script, &[("CP_FW_RULE", name)])
                },
            )
        }
        #[cfg(not(windows))]
        {
            Ok(FirewallRemoval::Removed(rule_name))
        }
    }
}

/// Outcome of `remove_native_earners_with_hooks`.
pub struct NativeRemovalSummary {
    pub removed: Vec<String>,
    pub notes: Vec<String>,
}

/// Stop every native earner listed in `<appDir>/native/state.json` whose PID passes
/// `entry_is_ours`, remove its firewall rule if any (recording any missing rule in
/// `notes`), and THEN remove its folder and `state.json`. Each removal holds the
/// earner's service lock, and `state.json` goes under the locks of all removed earners and
/// the lock of the list, so no entry is lost that nobody has looked at.
pub fn remove_native_earners_with_hooks(
    app_dir: &Path,
    hooks: &dyn UninstallHooks,
) -> Result<NativeRemovalSummary, String> {
    let native_dir = app_dir.join("native");
    match fs::symlink_metadata(&native_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(NativeRemovalSummary {
                removed: Vec::new(),
                notes: Vec::new(),
            });
        }
        Err(e) => {
            return Err(format!(
                "cannot inspect {}: {e}; keeping native/ and state.json",
                native_dir.display()
            ));
        }
        // A symlinked native/ could point the registry read and the earner deletions
        // anywhere; only a plain directory inside the data folder is cleaned.
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(format!(
                "refusing {}: it is not a plain directory; keeping it",
                native_dir.display()
            ));
        }
        Ok(_) => {}
    }
    let mut removed = Vec::new();
    let mut notes = Vec::new();
    let mut errors = Vec::new();

    let locks = ServiceLocks::new(app_dir);
    let deadline = Instant::now() + hooks.service_lock_wait();
    let mut handled: BTreeMap<String, NativeRegistryEntry> = BTreeMap::new();
    let mut failed: BTreeMap<String, String> = BTreeMap::new();
    let mut last_round = false;
    let mut last_look = false;
    let mut all_held: Option<Vec<ServiceLock>> = None;
    // The app may add or start an earner while cleanup waits for another one, and
    // `state.json` goes at the end and would take that entry along. So cleanup repeats
    // until the registry holds only entries it has handled as they are now. The first
    // round after the deadline is the last one, or an earner that keeps changing would
    // keep cleanup going. The check that ends it, and the removal of `state.json`, happen
    // under the locks of all removed earners, so no change of one of them falls in
    // between, and under the lock of the list, so no new earner is added in between.
    loop {
        let reg = match load_native_registry(app_dir) {
            Ok(reg) => reg.unwrap_or_default(),
            Err(e) => {
                errors.push(e);
                break;
            }
        };
        let changed: Vec<_> = reg
            .entries
            .into_iter()
            .filter(|(slug, entry)| handled.get(slug) != Some(entry))
            .collect();
        if changed.is_empty() {
            if !failed.is_empty() {
                break;
            }
            if all_held.is_some() {
                let nothing_new = |reg: &NativeRegistry| {
                    let mut entries = reg.entries.iter();
                    entries.all(|(slug, entry)| handled.get(slug) == Some(entry))
                };
                // A test changes the list here: another process can do so at any time.
                let _ = crate::fault::reached("last look", &native_dir);
                let gone = native_registry::remove_list(&locks, LIST_WAIT, nothing_new);
                let _ = crate::fault::reached("looked", &native_dir);
                match gone {
                    Ok(true) => break,
                    // Someone who holds a service may wait for the list, so let go of
                    // everything before waiting for that service.
                    Ok(false) if last_look => {
                        errors.push(
                            "native earners were still changing; keeping state.json".to_owned(),
                        );
                        break;
                    }
                    Ok(false) => {
                        last_look = Instant::now() >= deadline;
                        all_held = None;
                        continue;
                    }
                    Err(e) => {
                        errors.push(format!("{e}; keeping state.json"));
                        break;
                    }
                }
            }
            let slugs: BTreeSet<&String> = removed.iter().collect();
            match slugs
                .into_iter()
                .map(|slug| lock_native_earner(&locks, slug, deadline, hooks))
                .collect()
            {
                Ok(held) => all_held = Some(held),
                Err(e) => {
                    errors.push(format!("{e}; keeping state.json"));
                    break;
                }
            }
            continue;
        }
        all_held = None;
        if last_round {
            let slugs: Vec<_> = changed.into_iter().map(|(slug, _)| slug).collect();
            errors.push(format!(
                "native earners were still changing: {}; keeping state.json",
                slugs.join(", ")
            ));
            break;
        }
        last_round = Instant::now() >= deadline;
        for (slug, entry) in changed {
            handled.insert(slug.clone(), entry);
            failed.remove(&slug);
            let result = if is_valid_earner_slug(&slug) {
                lock_native_earner(&locks, &slug, deadline, hooks)
                    .map_err(|e| format!("{e}; keeping its folder and state.json"))
                    .and_then(|_held| {
                        remove_native_earner(app_dir, &slug, hooks, &mut handled, &mut notes)
                    })
            } else {
                Err(format!(
                    "refusing invalid native earner slug {slug:?}; keeping earner folders and state.json"
                ))
            };
            match result {
                Ok(()) if removed.contains(&slug) => {}
                Ok(()) => removed.push(slug),
                Err(e) => {
                    failed.insert(slug, e);
                }
            }
        }
    }
    errors.extend(failed.into_values());

    if errors.is_empty() {
        Ok(NativeRemovalSummary { removed, notes })
    } else {
        Err(errors.join("; "))
    }
}

/// Take the lock of one native earner, waiting until `deadline`. After a second of waiting
/// the user is told for which one. Once the deadline is over this is one try.
fn lock_native_earner(
    locks: &ServiceLocks,
    slug: &str,
    deadline: Instant,
    hooks: &dyn UninstallHooks,
) -> Result<ServiceLock, LockError> {
    let left = || deadline.saturating_duration_since(Instant::now());
    match locks.lock(slug, left().min(Duration::from_secs(1)), &|| false) {
        Err(LockError::TimeOver { .. }) if !left().is_zero() => {}
        result => return result,
    }
    hooks.say_now(&format!("Waiting for another change of {slug}."));
    locks.lock(slug, left(), &|| false)
}

/// Remove one native earner. The caller holds its service lock. The registry is read
/// again, because what it said before the wait may no longer be true, and `handled` gets
/// the entry this removal is for. An earner that has left the registry may still have a
/// folder, which goes too.
fn remove_native_earner(
    app_dir: &Path,
    slug: &str,
    hooks: &dyn UninstallHooks,
    handled: &mut BTreeMap<String, NativeRegistryEntry>,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let entry = load_native_registry(app_dir)
        .map_err(|e| format!("{slug}: {e}"))?
        .unwrap_or_default()
        .entries
        .remove(slug);
    match &entry {
        Some(entry) => handled.insert(slug.to_owned(), entry.clone()),
        None => handled.remove(slug),
    };
    if let Some(entry) = entry {
        if entry.pid > 0 || may_be_starting(&entry) {
            // The stop compares the start time as it is now. It is read first: a number that gets
            // another process after this has another time, and the stop leaves that one alone.
            // Of a start that was not confirmed nothing is stopped, and it can have no number.
            let time_now = match may_be_starting(&entry) {
                true => entry.create_time,
                false => match hooks.process_identity(entry.pid) {
                    ProcessProbe::Alive(live) => live.create_time_ms,
                    _ => entry.create_time,
                },
            };
            match check_entry_ownership(&entry, hooks) {
                EntryOwnership::Ours => {
                    hooks
                        .stop_verified_native_process(slug, entry.pid, &entry.exe_path, time_now)
                        .map_err(|e| format!("{slug} (stop): {e}"))?;
                    // The stop leaves a process with another start time alone, and the clock can
                    // be set right before it.
                    if check_entry_ownership(&entry, hooks) != EntryOwnership::NotOurs {
                        return Err(format!(
                            "{slug} (stop): pid {} may still run; keeping earner folder and state.json",
                            entry.pid
                        ));
                    }
                }
                EntryOwnership::NotOurs => notes.push(format!(
                    "Skipped PID {} for native earner {slug} (process exited or identity did not match).",
                    entry.pid
                )),
                EntryOwnership::Unknown(reason) => {
                    return Err(format!(
                        "{slug} (pid {}): cannot verify process identity ({reason}); keeping earner folder and state.json",
                        entry.pid
                    ));
                }
            }
        }
        if !entry.firewall_block.is_empty() {
            match hooks.remove_native_firewall(slug, &entry.bin_path) {
                Ok(FirewallRemoval::Removed(_)) => {}
                Ok(FirewallRemoval::NotFound(rule)) => notes.push(format!(
                    "Expected firewall rule was not found (no rules matched): {rule}"
                )),
                Err(e) => return Err(format!("{slug} (firewall): {e}")),
            }
        }
    }
    let slug_dir = app_dir.join("native").join(slug);
    match fs::symlink_metadata(&slug_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{slug} (inspect): {e}")),
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "{slug} (delete): refusing a symlinked earner folder"
        )),
        Ok(_) => hooks
            .remove_dir_all(&slug_dir)
            .map_err(|e| format!("{slug} (delete): {e}")),
    }
}

/// Refuse any target directory that is or contains a protected Secure VM root directory
/// (`MACVM_ROOT_DIR`, `WINVM_PRODUCT_DATA_DIR`, or `hooks.secure_vm_dir()`).
pub fn check_not_containing_protected_vm_dir(
    target: &Path,
    extra_vm_dir: Option<&Path>,
) -> Result<(), String> {
    let mut protected: Vec<PathBuf> = vec![
        PathBuf::from(MACVM_ROOT_DIR),
        PathBuf::from(WINVM_PRODUCT_DATA_DIR),
    ];
    if let Some(vm) = extra_vm_dir {
        protected.push(vm.to_path_buf());
    }

    let canon_target = fs::canonicalize(target).ok();
    let Some(real_target) = crate::handover::folder::real_path(target) else {
        return Err(format!(
            "refusing to delete {} because it goes back (..) over a folder that does not exist",
            target.display()
        ));
    };
    // Every folder above a named VM is above the default one too, so only the place itself is
    // left to ask about.
    for target in [target, &real_target] {
        if let Some(vm) = crate::handover::folder::named_vm_folder(target) {
            return Err(format!(
                "refusing to delete {} because it belongs to a protected Secure VM ({vm}...)",
                target.display()
            ));
        }
    }
    for vm_root in protected {
        if path_is_same_or_ancestor(target, &vm_root)
            || path_is_same_or_ancestor(&real_target, &vm_root)
        {
            return Err(format!(
                "refusing to delete {} because it is or contains protected Secure VM directory {}",
                target.display(),
                vm_root.display()
            ));
        }
        if let (Some(ct), Ok(cvm)) = (&canon_target, fs::canonicalize(&vm_root))
            && (ct == &cvm || cvm.starts_with(ct))
        {
            return Err(format!(
                "refusing to delete {} because it resolves to or contains protected Secure VM directory {}",
                target.display(),
                vm_root.display()
            ));
        }
    }
    Ok(())
}

/// Is this the text of a Windows path? One is judged by its text on every system. Elsewhere a
/// `\`, or a dot or space at the end, may be a part of any other name.
pub(crate) fn is_windows_path(raw: &str) -> bool {
    let raw = raw.as_bytes();
    cfg!(windows)
        || raw.starts_with(b"\\")
        || (raw.len() >= 2 && raw[0].is_ascii_alphabetic() && raw[1] == b':')
}

/// `p` as text that can be compared: one kind of separator. A Windows path also loses what
/// Windows itself ignores: large letters, the prefixes `\\?\` and `\\.\`, and the dots and
/// spaces at the end of a name. Below `\\?\` those count, but here two places are rather one
/// too many times than one too few the same.
pub(crate) fn comparable_path(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let windows = is_windows_path(&raw);
    let mut text = if windows || raw.contains('\\') {
        raw.replace('\\', "/").to_ascii_lowercase()
    } else {
        raw.into_owned()
    };
    if windows {
        for (prefix, place) in [
            ("//?/unc/", "//"),
            ("//./unc/", "//"),
            ("//?/", ""),
            ("//./", ""),
            ("/??/", ""),
        ] {
            if let Some(rest) = text.strip_prefix(prefix) {
                text = format!("{place}{}", rest.trim_start_matches('/'));
                break;
            }
        }
    }
    let mut out = String::with_capacity(text.len());
    if text.starts_with('/') {
        out.push('/');
    }
    for mut part in text.split('/') {
        if windows && part != ".." {
            part = part.trim_end_matches(['.', ' ']);
        }
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() && !out.ends_with('/') {
            out.push('/');
        }
        out.push_str(part);
    }
    out
}

pub(crate) fn path_is_same_or_ancestor(ancestor: &Path, descendant: &Path) -> bool {
    let a = comparable_path(ancestor);
    let d = comparable_path(descendant);
    if a == d {
        return true;
    }
    if a == "/" {
        return d.starts_with('/');
    }
    d.strip_prefix(&a).is_some_and(|rest| rest.starts_with('/'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HelperScope {
    Proceed,
    AnotherFolder(String),
    /// It serves this folder, but it starts this other program, which is there.
    AnotherCopy(String),
    Refuse(String),
}

/// Decide whether cleanup for `app_dir` may stop and remove the account-wide helper.
/// Returns the held registration lock with the decision, so the registration cannot
/// change between this proof and the stop. Fails closed: a lock timeout, a lock error,
/// an unreadable registration or an unproven folder all refuse.
fn helper_scope_for_uninstall(
    app_dir: &Path,
    helper: &dyn HelperManager,
    wait: std::time::Duration,
    account_wide: bool,
) -> (Option<crate::helper::RegistrationLock>, HelperScope) {
    let deadline = std::time::Instant::now() + wait;
    let lock = loop {
        match helper.try_lock_registration() {
            Ok(Some(lock)) => break lock,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Ok(None) => {
                return (
                    None,
                    HelperScope::Refuse(
                        "another CashPilot Club process holds the helper registration; run the cleanup again when it finishes".to_owned(),
                    ),
                );
            }
            Err(e) => {
                return (
                    None,
                    HelperScope::Refuse(format!("cannot lock the helper registration: {e}")),
                );
            }
        }
    };
    (Some(lock), scope_of(helper, app_dir, account_wide))
}

/// The answer of [`helper_scope_for_uninstall`] at this moment. Without its lock the registration
/// can change right after.
fn scope_of(helper: &dyn HelperManager, app_dir: &Path, account_wide: bool) -> HelperScope {
    if account_wide {
        return HelperScope::Proceed;
    }
    match helper.registration_binding(app_dir) {
        Ok(None) | Ok(Some(RegistrationBinding::NotRegistered)) => HelperScope::Proceed,
        Ok(Some(RegistrationBinding::ThisFolder)) => match helper.registered_to_another_copy() {
            Ok(None) => HelperScope::Proceed,
            Ok(Some(program)) => HelperScope::AnotherCopy(program),
            Err(e) => HelperScope::Refuse(format!("cannot read what the helper starts: {e}")),
        },
        Ok(Some(RegistrationBinding::AnotherFolder(dir))) => HelperScope::AnotherFolder(dir),
        Ok(Some(RegistrationBinding::Unknown(reason))) => HelperScope::Refuse(reason),
        Err(e) => HelperScope::Refuse(format!("cannot read the helper registration: {e}")),
    }
}

/// Whether the task of another copy runs a helper. An error: nobody can say. The helper of an
/// earlier version does not know the lock of the helper, so a free lock alone proves nothing.
fn task_runs(helper: &dyn HelperManager) -> Result<bool, String> {
    let status = helper.status_with_timeout(crate::helper::DEFAULT_STOP_TIMEOUT);
    status.map(|st| st.running)
}

/// Take the lock of the helper, or keep `mine`. `None`: the registered helper runs and has it, and
/// the cleanup ends that one itself. An error: somebody else has it, such as a helper started by
/// hand, or nobody can say. That one stays, and the cleanup ends.
///
/// So it does when the task of another copy works on this folder, also while that task waits:
/// Windows can start it in the middle of the cleanup, and then half of the data would be gone.
fn look_for_the_helper(
    app_dir: &Path,
    mine: Option<HelperLock>,
    helper: &dyn HelperManager,
    hooks: &dyn UninstallHooks,
    scope: impl FnOnce() -> HelperScope,
) -> Result<Option<HelperLock>, InUse> {
    let free = match mine {
        Some(lock) => Some(lock),
        None => HelperLock::try_take(app_dir)
            .map_err(|e| TurnError::Failed(format!("cannot lock {HELPER_LOCK_FILE}: {e}")))?,
    };
    let scope = scope();
    if let HelperScope::AnotherCopy(program) = scope {
        return Err(InUse::ByAnotherCopy(program));
    }
    if free.is_some() {
        return Ok(free);
    }
    if scope != HelperScope::Proceed {
        return Err(TurnError::HelperStays.into());
    }
    match helper.status_with_timeout(crate::helper::DEFAULT_STOP_TIMEOUT) {
        Ok(st) if st.running => {}
        Ok(_) => return Err(TurnError::HelperStays.into()),
        Err(e) => return Err(TurnError::Failed(e).into()),
    }
    // Another copy can have the lock while the registered one runs and waits for it.
    match helper.running_helper(crate::helper::DEFAULT_STOP_TIMEOUT) {
        Ok(Some(registered)) if has_the_lock(app_dir, &registered, hooks) => Ok(None),
        Ok(_) => Err(TurnError::HelperStays.into()),
        Err(e) => Err(TurnError::Failed(e).into()),
    }
}

/// Whether `registered` is who has the lock of the helper. That one has noted itself. `false` also
/// when nobody can say, such as when the note is missing or an old one.
///
/// Windows names only the program. So a copy of the registered program that somebody started by
/// hand counts as the registered helper there.
fn has_the_lock(app_dir: &Path, registered: &RunningHelper, hooks: &dyn UninstallHooks) -> bool {
    #[derive(serde::Deserialize)]
    struct Holder {
        exe: String,
        pid: i32,
        started: i64,
    }
    let note = crate::crypto::read_regular_file_nonblocking(&app_dir.join(HELPER_RUN_RECORD));
    let Some(holder) = note
        .ok()
        .and_then(|note| serde_json::from_str::<Holder>(&note).ok())
    else {
        return false;
    };
    let lives = matches!(hooks.process_identity(holder.pid),
        ProcessProbe::Alive(id) if holder.started > 0 && id.create_time_ms == holder.started);
    lives
        && match registered {
            RunningHelper::Process(pid) => i64::from(*pid) == i64::from(holder.pid),
            RunningHelper::Program(program) => {
                let real = |path: &str| fs::canonicalize(path).ok();
                same_path(&holder.exe, program, TargetOs::current())
                    || real(program).is_some_and(|path| Some(path) == real(&holder.exe))
            }
        }
}

/// Execute the `--uninstall-cleanup` sequence. Every step runs even if an earlier
/// step failed; exit code is 1 if any step failed, 0 otherwise.
pub fn run_uninstall(
    app_dir: &Path,
    opts: &UninstallOptions,
    helper: &dyn HelperManager,
    keychain: &dyn KeychainBackend,
    hooks: &dyn UninstallHooks,
) -> UninstallReport {
    let mut report = UninstallReport::default();
    // Validation, locking and erase all act on one lexically normalized path: `app/.`
    // or `app/` names `app`, and a rename of `app/.` would fail after the folder was
    // already cleared. Symlinks are not resolved; `..` stays and is refused below.
    let normalized: PathBuf = app_dir.components().collect();
    let app_dir = normalized.as_path();

    // Nothing is written into the folder of a Secure VM, not even a lock file.
    let vm_free = crate::handover::folder::check_not_secure_vm(app_dir)
        .map_err(|problem| problem.to_string())
        .and_then(|()| {
            check_not_containing_protected_vm_dir(app_dir, hooks.secure_vm_dir().as_deref())
        });
    if let Err(refusal) = vm_free {
        report.failures.push(refusal);
        report.exit_code = 1;
        return report;
    }

    // An earlier cleanup of this path stopped because another installation took the
    // folder's place. While that installation is still there, this cleanup is not
    // for it: refuse before anything is stopped or removed (r15c re-check F2).
    if let Some(refusal) = replacement_still_present(app_dir) {
        report.failures.push(refusal);
        report.replaced = true;
        report.exit_code = EXIT_REPLACED;
        return report;
    }

    // 0. Takeover and cleanup act on the same installation. Hold the folder's
    //    `.takeover.lock` for the whole cleanup, so a migration that already checked the
    //    key never commits while this erase removes the folder (CodeRabbit #1434).
    //    An unsafe folder (HOME, a root, a symlink) is never locked: no lock file is
    //    created there, and every destructive step below refuses it anyway.
    let lockable = safe_data_dir(app_dir, hooks.user_home().as_deref()).is_ok();
    //    Nobody may run the app on data that go. The turn of a window makes the helper give way
    //    and keeps a new window out until the folder is gone. It comes before every other step,
    //    so a refusal has changed nothing.
    let is_there = fs::symlink_metadata(app_dir).is_ok_and(|meta| meta.is_dir());
    //    Whose helper it is comes first of all: one that gives way may end its process, and
    //    nobody starts one again that somebody started by hand. Its lock would then be free, as
    //    if the folder were not in use. A free lock is kept from here to the end, so no helper
    //    begins meanwhile.
    let (mut free_helper, mut turn) = (None, None);
    if opts.delete_data && lockable && is_there {
        let scope = || scope_of(helper, app_dir, opts.remove_account_helper);
        match look_for_the_helper(app_dir, None, helper, hooks, scope) {
            Ok(free) => free_helper = free,
            Err(why) => return report.stop_because_in_use(app_dir, why),
        }
        let limit = hooks.installation_lock_wait();
        match WorkTurn::for_window(app_dir, limit, &|| false) {
            Ok(window) => turn = Some(window),
            Err(why) => return report.stop_because_in_use(app_dir, why),
        }
    }
    let lock_res = if lockable {
        lock_installation(app_dir, hooks.installation_lock_wait())
    } else {
        Ok(None)
    };
    let mut installation_lock = match lock_res {
        Ok(lock) => lock,
        Err(err) => {
            report.failures.push(err);
            report.exit_code = 1;
            return report;
        }
    };
    if let Some(lock) = &mut installation_lock {
        // The folder was not there a moment ago: somebody has just opened CashPilot.
        if opts.delete_data && turn.is_none() {
            return report.stop_because_in_use(app_dir, TurnError::AnotherWindow);
        }
        lock.turn = turn;
        lock.helper = free_helper;
    }

    // 1. Stop and uninstall background helper.
    //    Decide whether shutdown is confirmed from `status()` after `stop()` (as Go does),
    //    rather than trusting `stop()`'s localized error text when the service is already stopped.
    //    When `stop()` succeeded and the helper is still winding down (e.g. systemd `deactivating`),
    //    poll `status()` up to the remaining `DEFAULT_STOP_TIMEOUT` deadline before deciding.
    let mut helper_shutdown_unconfirmed = false;
    //    Docker earners are daemon-wide, so their removal also needs every helper of
    //    the account stopped, a sibling folder's helper included; that one is not
    //    stopped here (it is not this folder's), so a running one blocks the removal.
    let mut account_helper_running: Option<String> = None;
    //    The registration is account-wide: a sibling data folder may own it. Hold the
    //    account-wide registration lock (a takeover cannot swap the registration under
    //    this check), and stop or remove the helper only when it is proven to serve
    //    this folder. Another folder's helper is left alone. Unknown is a failure.
    let (_registration_lock, helper_scope) = helper_scope_for_uninstall(
        app_dir,
        helper,
        hooks.installation_lock_wait(),
        opts.remove_account_helper,
    );
    //    Look for the helper again, now that the registration cannot change any more, and before
    //    anything is stopped.
    if let Some(lock) = &mut installation_lock
        && lock.turn.is_some()
    {
        let mine = lock.helper.take();
        match look_for_the_helper(app_dir, mine, helper, hooks, || helper_scope.clone()) {
            Ok(free) => lock.helper = free,
            Err(why) => return report.stop_because_in_use(app_dir, why),
        }
    }
    match &helper_scope {
        HelperScope::Proceed => {}
        HelperScope::AnotherFolder(dir) => {
            report.lines.push(format!(
                "Kept the background helper: it serves another data folder ({dir}). Pass --remove-account-helper to remove it anyway."
            ));
            if opts.remove_all_desktop_containers {
                match helper.status_with_timeout(crate::helper::DEFAULT_STOP_TIMEOUT) {
                    Ok(st) if !st.running => {}
                    Ok(_) => {
                        account_helper_running =
                            Some(format!("the background helper of {dir} is running"));
                    }
                    Err(e) => {
                        account_helper_running = Some(format!(
                            "cannot tell whether the background helper of {dir} is running ({e})"
                        ));
                    }
                }
            }
        }
        HelperScope::AnotherCopy(program) => {
            report.lines.push(format!(
                "Kept the background helper: it starts another copy of CashPilot Club ({program}). Pass --remove-account-helper to remove it anyway."
            ));
            // It serves this folder, so while it runs it could start every earner again. One that
            // was started by hand has only the lock. A free lock is kept to the end.
            if opts.remove_earners || opts.remove_all_desktop_containers {
                let mut runs = task_runs(helper);
                if let (Ok(false), Some(lock)) = (&runs, &mut installation_lock)
                    && lock.helper.is_none()
                {
                    runs = HelperLock::try_take(app_dir)
                        .map(|free| {
                            lock.helper = free;
                            lock.helper.is_none()
                        })
                        .map_err(|e| format!("cannot lock {HELPER_LOCK_FILE}: {e}"));
                }
                let still = match runs {
                    Ok(false) => None,
                    Ok(true) => Some("it is running".to_owned()),
                    Err(e) => Some(format!("cannot tell whether it is running ({e})")),
                };
                if let Some(why) = still {
                    helper_shutdown_unconfirmed = true;
                    report.failures.push(format!(
                        "kept the background helper of {program}: {why}. Quit it, or pass --remove-account-helper to stop and remove it, then run the cleanup again"
                    ));
                }
            }
        }
        HelperScope::Refuse(reason) => {
            helper_shutdown_unconfirmed = true;
            report.failures.push(format!(
                "kept the background helper: cannot prove it serves {}: {reason}. Pass --remove-account-helper to remove it anyway",
                app_dir.display()
            ));
        }
    }
    if matches!(helper_scope, HelperScope::Proceed) {
        let deadline = std::time::Instant::now() + crate::helper::DEFAULT_STOP_TIMEOUT;
        let stop_err = helper
            .stop_with_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .err();
        let status_res = loop {
            let now = std::time::Instant::now();
            let remaining = deadline.saturating_duration_since(now);
            match helper.status_with_timeout(remaining) {
                Ok(st) if !st.running => break Ok(st),
                Ok(st) => {
                    if stop_err.is_some() || now >= deadline {
                        break Ok(st);
                    }
                    let sleep_for = crate::helper::DEFAULT_STOP_POLL.min(remaining);
                    if sleep_for.is_zero() {
                        break Ok(st);
                    }
                    std::thread::sleep(sleep_for);
                }
                Err(e) => break Err(e),
            }
        };
        match status_res {
            Err(err) => {
                helper_shutdown_unconfirmed = true;
                if let Some(se) = stop_err {
                    report
                        .failures
                        .push(format!("failed to stop background helper: {se}"));
                }
                report
                    .failures
                    .push(format!("helper status check failed: {err}"));
            }
            Ok(st) if st.running => {
                helper_shutdown_unconfirmed = true;
                if let Some(se) = stop_err {
                    report
                        .failures
                        .push(format!("failed to stop background helper: {se}"));
                }
                report.failures.push(format!(
                    "background helper ({}) is still running after stop; keeping registration",
                    st.label
                ));
            }
            Ok(st) if !st.installed => {
                report
                    .lines
                    .push("No background helper was registered.".to_owned());
            }
            Ok(st) => match helper.uninstall() {
                Ok(()) => report
                    .lines
                    .push(format!("Removed background helper ({}).", st.label)),
                Err(err) => {
                    helper_shutdown_unconfirmed = true;
                    report.failures.push(format!(
                        "failed to remove background helper ({}): {err}",
                        st.label
                    ));
                }
            },
        }
    }
    //    The registered helper had the lock, or so it seemed: another one beside it stays. The
    //    report says that the registered one is gone.
    if let Some(lock) = &mut installation_lock
        && lock.turn.is_some()
        && lock.helper.is_none()
        && !helper_shutdown_unconfirmed
    {
        match HelperLock::after_the_helper(app_dir, hooks.installation_lock_wait()) {
            Ok(helper) => lock.helper = Some(helper),
            Err(why) => return report.stop_because_in_use(app_dir, why),
        }
    }
    // 2. Disarm RunOnce value.
    match hooks.disarm_run_once() {
        Ok(()) if cfg!(windows) => report
            .lines
            .push("Removed setup resume entry (!CashPilotResumeSetup).".to_owned()),
        Ok(()) => {}
        Err(err) => report
            .failures
            .push(format!("failed to remove RunOnce entry: {err}")),
    }

    // 3. Docker earners. Their labels name no data folder, so they are removed only by
    //    the explicit daemon-wide choice, and only once the helper (which could start
    //    them again) is confirmed stopped.
    //    The registration lock is still held, so no takeover installs or starts a
    //    helper between this check and the removal.
    if opts.remove_all_desktop_containers && helper_shutdown_unconfirmed {
        report.failures.push(
            "skipped removing Docker earner containers because background helper shutdown could not be confirmed"
                .to_owned(),
        );
    } else if let (true, Some(why)) = (opts.remove_all_desktop_containers, &account_helper_running)
    {
        report.failures.push(format!(
            "skipped removing Docker earner containers: {why}, and it could start them again. Quit it, or pass --remove-account-helper to stop and remove it, then run the cleanup again"
        ));
    } else if opts.remove_all_desktop_containers {
        match hooks.remove_containers() {
            Ok(names) if names.is_empty() => {
                report
                    .lines
                    .push("No CashPilot Club earner containers found.".to_owned());
            }
            Ok(names) => {
                report.lines.push(format!(
                    "Removed {} earner container(s): {}",
                    names.len(),
                    names.join(", ")
                ));
            }
            Err(err) => report
                .failures
                .push(format!("failed to remove earner containers: {err}")),
        }
        report.lines.push(KEPT_DOCKER_NETWORK.to_owned());
    } else if opts.remove_earners {
        report.lines.push(format!(
            "Kept Docker earner containers: their labels do not name a data folder, so this cleanup cannot tell this folder's containers from another installation's. Pass --remove-all-desktop-containers to remove every CashPilot Club Desktop container on this Docker daemon, or run{MANUAL_DOCKER_REMOVE_WHERE}: {MANUAL_DOCKER_REMOVE_CMD}"
        ));
    } else {
        report
            .lines
            .push("Kept earner containers (--remove-earners not set).".to_owned());
    }

    drop(_registration_lock);

    // 4. Stop verified native earners, remove their firewall rules, then remove their folders (M6).
    //    Confirm helper shutdown BEFORE native cleanup (#7/#17/#18/#45), and validate `app_dir`
    //    for BOTH `--remove-earners` and `--delete-data` so pointing `--data-dir` at `$HOME`,
    //    `/`, a dangling symlink, or a Secure VM directory cannot touch `native/`.
    let mut native_removal_failed = false;
    if opts.remove_earners || opts.delete_data {
        let home = hooks.user_home();
        let vm_dir = hooks.secure_vm_dir();
        if helper_shutdown_unconfirmed {
            native_removal_failed = true;
            report.failures.push(
                "skipped native earner cleanup because background helper shutdown could not be confirmed"
                    .to_owned(),
            );
        } else if let Err(lost) =
            installation_lock_still_current(app_dir, installation_lock.as_ref())
        {
            native_removal_failed = true;
            match lost {
                LockCheck::Replaced => {
                    report.stop_for_replacement(app_dir, "skipped native earner cleanup");
                }
                LockCheck::Error(err) => report
                    .failures
                    .push(format!("skipped native earner cleanup: {err}")),
            }
        } else if installation_lock.is_none() {
            // Cleanup holds no lock on an installation at this path: there was none
            // (absent, not a folder, or unsafe) when it took its locks. Native earners
            // are never removed without that lock, whatever is at the path now, so an
            // installation that appears at any point keeps its native state (r15c
            // re-check F1). An unsafe path is still reported as unsafe.
            if let Err(err) = safe_data_dir(app_dir, home.as_deref()) {
                native_removal_failed = true;
                report.failures.push(format!(
                    "refused native earner cleanup for unsafe data folder: {err}"
                ));
            } else if fs::symlink_metadata(app_dir).is_ok() {
                native_removal_failed = true;
                report.stop_for_replacement(app_dir, "skipped native earner cleanup");
            }
        } else if let Err(err) = safe_data_dir(app_dir, home.as_deref())
            .and_then(|()| check_not_containing_protected_vm_dir(app_dir, vm_dir.as_deref()))
            .and_then(|()| {
                // `--delete-data` alone removes native earners only as part of the
                // erase, so it must first pass the erase check of step 5. A folder
                // step 5 will refuse keeps its native state. An explicit
                // `--remove-earners` keeps its own, wider rule.
                if opts.delete_data && !opts.remove_earners && fs::symlink_metadata(app_dir).is_ok()
                {
                    safe_data_dir_for_delete(app_dir, home.as_deref())
                } else {
                    Ok(())
                }
            })
        {
            native_removal_failed = true;
            report.failures.push(format!(
                "refused native earner cleanup for unsafe data folder: {err}"
            ));
        } else {
            hooks.before_native_removal();
            match remove_native_earners_with_hooks(app_dir, hooks) {
                Ok(summary) => {
                    report.lines.extend(summary.notes);
                    if !summary.removed.is_empty() {
                        report.lines.push(format!(
                            "Removed {} native earner(s): {}",
                            summary.removed.len(),
                            summary.removed.join(", ")
                        ));
                    }
                }
                Err(err) => {
                    native_removal_failed = true;
                    report
                        .failures
                        .push(format!("failed to remove native earners: {err}"));
                }
            }
        }
    }

    // 5. Optionally delete keychain secrets and the resolved app folder.
    //    Minor 1 & 2: validate `safe_data_dir_for_delete` and protected VM roots BEFORE deleting keychain secrets!
    //    Addendum #1: if step 4 failed (e.g. unreadable process identity or corrupt state.json),
    //    SKIP deleting keychain secrets and the app folder so `native/` and `state.json` are kept!
    if opts.delete_data {
        let skipped = if opts.delete_shared_keychain {
            "the shared keychain entries and data folder"
        } else {
            "data folder"
        };
        if helper_shutdown_unconfirmed {
            report.failures.push(format!(
                "skipped deleting {skipped} {} because background helper shutdown could not be confirmed",
                app_dir.display()
            ));
        } else if native_removal_failed {
            report.failures.push(format!(
                "skipped deleting {skipped} {} because native earner removal failed (keeping native/ and state.json)",
                app_dir.display()
            ));
        } else {
            let home = hooks.user_home();
            let vm_dir = hooks.secure_vm_dir();
            match fs::symlink_metadata(app_dir) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if opts.delete_shared_keychain {
                        report.failures.push(format!(
                            "refused --delete-shared-keychain because data folder {} does not exist; --delete-shared-keychain must accompany the initial --delete-data erase",
                            app_dir.display()
                        ));
                    } else {
                        report.lines.push(format!(
                            "Data folder does not exist (no-op; keeping shared keychain entries): {}",
                            app_dir.display()
                        ));
                    }
                }
                Err(e) => {
                    report.failures.push(format!(
                        "refused to delete unreadable data folder {}: {e}",
                        app_dir.display()
                    ));
                }
                Ok(_) => match safe_data_dir_for_delete(app_dir, home.as_deref()).and_then(|()| {
                    check_not_containing_protected_vm_dir(app_dir, vm_dir.as_deref())
                }) {
                    Err(err) => report
                        .failures
                        .push(format!("refused to delete unsafe data folder: {err}")),
                    Ok(()) if !opts.delete_shared_keychain => {
                        // The keychain entries are fixed per OS account, not per data
                        // folder: another folder may hold ciphertext under the same master
                        // key. A folder-scoped erase never proves it is the last consumer,
                        // so it keeps them and needs no keychain access at all.
                        let before = report.failures.len();
                        delete_data_folder(app_dir, hooks, &mut installation_lock, &mut report);
                        if report.failures.len() == before {
                            let mut note = String::from(
                                "Kept the shared keychain entries. You cannot use --delete-shared-keychain after erasing this folder. Keep the keys if you have any other data folder for Desktop.",
                            );
                            if cfg!(target_os = "macos") {
                                use crate::keychain::{
                                    ACCOUNT_SECUREVM_PASSWORDS, ALL_KEYCHAIN_ACCOUNTS,
                                    KEYRING_SERVICE,
                                };
                                note.push_str(&format!(
                                    " If this was your only folder, search Keychain Access for {KEYRING_SERVICE}. Double-click each item with that name. Check the Account field. Keep the item whose Account is {ACCOUNT_SECUREVM_PASSWORDS} for the Secure VM. Delete only items whose Account matches a value in this list.\n{}",
                                    ALL_KEYCHAIN_ACCOUNTS.join(", ")
                                ));
                            }
                            report.lines.push(note);
                        }
                    }
                    Ok(()) => {
                        erase_shared_keychain_then_folder(
                            app_dir,
                            keychain,
                            hooks,
                            &mut installation_lock,
                            &mut report,
                        );
                    }
                },
            }
        }
    } else {
        report
            .lines
            .push(format!("Kept data folder: {}", app_dir.display()));
    }

    // 6. Never delete the Secure VM folder; note if present.
    if let Some(vm_dir) = hooks.secure_vm_dir()
        && vm_dir.exists()
    {
        report.lines.push(format!(
            "Kept Secure VM data folder (never removed by uninstall): {}",
            vm_dir.display()
        ));
    }

    report.exit_code = if report.replaced {
        EXIT_REPLACED
    } else if report.failures.is_empty() {
        0
    } else {
        1
    };
    report
}

/// The content of every `.cashpilot-erasing` this process writes: the request and a
/// token of this run, so the erase can tell its own marker from another cleanup's (or
/// from no marker) after it renames the folder.
fn erase_run_marker() -> &'static [u8] {
    static MARKER: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    MARKER.get_or_init(|| {
        let mut rand = [0u8; 16];
        let token = if getrandom::fill(&mut rand).is_ok() {
            rand.iter().map(|b| format!("{b:02x}")).collect::<String>()
        } else {
            format!(
                "{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default()
            )
        };
        format!("--delete-data\nrun={}-{token}\n", std::process::id()).into_bytes()
    })
}

/// Whether the erase marker in `dir` is the one this run wrote.
fn holds_our_erase_marker(dir: &Path) -> bool {
    crate::crypto::read_regular_file_nonblocking(&dir.join(ERASE_MARKER_FILE)).is_ok_and(|text| {
        let bytes = text.as_bytes();
        bytes.strip_suffix(FILES_ONLY).unwrap_or(bytes) == erase_run_marker()
    })
}

// If the process stops after removing the key files, the next run still knows
// why this folder can be erased without contacting Secret Service.
const FILES_ONLY: &[u8] = b"file-keys-only\n";

fn uses_key_files(dir: &Path) -> bool {
    use crate::keychain::{
        FALLBACK_FLEET_KEY, FALLBACK_MASTER_KEY, FALLBACK_PAIRING, FALLBACK_PAIRING_ALT,
    };
    let files = [
        FALLBACK_MASTER_KEY,
        FALLBACK_FLEET_KEY,
        FALLBACK_PAIRING,
        FALLBACK_PAIRING_ALT,
    ];
    let local_file =
        |name: &str| fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.len() > 0);
    files.into_iter().any(local_file)
        || (local_file(ERASE_MARKER_FILE)
            && crate::crypto::read_regular_file_nonblocking(&dir.join(ERASE_MARKER_FILE))
                .is_ok_and(|text| {
                    text.starts_with("--delete-data\nrun=") && text.as_bytes().ends_with(FILES_ONLY)
                }))
}

/// `--delete-data --delete-shared-keychain` on a folder that passed every check. Deleting
/// the master key cannot be undone and leaves this folder's ciphertext unreadable, so the
/// erase is recorded first: `.cashpilot-erasing` is written (under `.takeover.lock`)
/// before any key goes. From then on CashPilot refuses to open the folder (`erasing`)
/// and a retry of the same cleanup finishes both steps. Nothing is deleted when the
/// folder is not locked or the marker cannot be written.
fn erase_shared_keychain_then_folder(
    app_dir: &Path,
    keychain: &dyn KeychainBackend,
    hooks: &dyn UninstallHooks,
    installation_lock: &mut Option<HeldFolder>,
    report: &mut UninstallReport,
) {
    let Some(held) = installation_lock.as_mut() else {
        report.stop_for_replacement(
            app_dir,
            "refused --delete-shared-keychain, skipped deleting the keychain entries and erasing the data folder",
        );
        return;
    };
    // A login keyring can be locked even when there are also keys on disk.
    // Probe before marking, then check ownership again after the D-Bus calls.
    if !keychain.is_always_present() {
        use crate::handover::texts;
        match keychain.check_for_cleanup() {
            Ok(()) => {}
            Err(KeychainError::Unavailable(_)) if uses_key_files(app_dir) => {
                held.file_keys_only = true;
                let before = report.failures.len();
                delete_data_folder(app_dir, hooks, installation_lock, report);
                if report.failures.len() == before {
                    report.lines.push(texts::erased_key_files());
                }
                return;
            }
            Err(KeychainError::Unavailable(_)) => {
                report.failures.push(texts::no_keyring());
                return;
            }
            Err(_) => {
                report.failures.push(texts::unlock_for_cleanup());
                return;
            }
        }
    }
    // The folder at the path must still be the one whose lock this cleanup holds, before
    // the marker goes in and again after, so a folder that replaced it is never marked
    // and no key is deleted for it (r15b re-check I10/I11).
    match installation_lock_still_current(app_dir, installation_lock.as_ref()) {
        Ok(()) => {}
        Err(LockCheck::Replaced) => {
            report.stop_for_replacement(
                app_dir,
                "refused --delete-shared-keychain, skipped deleting the keychain entries and erasing the data folder",
            );
            return;
        }
        Err(LockCheck::Error(err)) => {
            report.failures.push(format!(
                "refused --delete-shared-keychain: {err}; skipped deleting the keychain entries and erasing the data folder"
            ));
            return;
        }
    }
    if let Err(err) = write_erase_marker(app_dir, hooks, false) {
        report.failures.push(format!(
            "could not mark data folder {} for erasing ({err}); skipped deleting the keychain entries and erasing the data folder",
            app_dir.display()
        ));
        return;
    }
    if let Err(lost) = installation_lock_still_current(app_dir, installation_lock.as_ref()) {
        if holds_our_erase_marker(app_dir) {
            let _ = fs::remove_file(app_dir.join(ERASE_MARKER_FILE));
        }
        match lost {
            LockCheck::Replaced => report.stop_for_replacement(
                app_dir,
                "refused --delete-shared-keychain, skipped deleting the keychain entries and erasing the data folder",
            ),
            LockCheck::Error(err) => report.failures.push(format!(
                "refused --delete-shared-keychain: {err}; skipped deleting the keychain entries and erasing the data folder"
            )),
        }
        return;
    }
    match delete_all_keychain_secrets(keychain) {
        Ok(()) => {
            report
                .lines
                .push("Removed the shared keychain entries of this account.".to_owned());
            delete_data_folder(app_dir, hooks, installation_lock, report);
        }
        // Keep the folder with its marker: some keys may be gone already, so the folder
        // is never opened again, and a retry deletes the remaining keys and the folder.
        Err(err) => report.failures.push(format!(
            "could not confirm that the shared keychain entries were removed ({err}); data folder {} is marked for erasing and CashPilot Club will not open it. Run the same cleanup again (with --delete-shared-keychain) to finish",
            app_dir.display()
        )),
    }
}

/// Write this run's erase marker in `app_dir`. When the marker was renamed into place
/// but its folder could not be synced, it is already visible: the error says so, so
/// the operator knows CashPilot will refuse to open the folder (`erasing`) until the
/// same cleanup runs again and finishes. Either way no key and no folder is deleted.
fn write_erase_marker(
    app_dir: &Path,
    hooks: &dyn UninstallHooks,
    file_keys_only: bool,
) -> Result<(), String> {
    let mut marker = erase_run_marker().to_vec();
    if file_keys_only {
        marker.extend_from_slice(FILES_ONLY);
    }
    match hooks.write_erase_marker(&app_dir.join(ERASE_MARKER_FILE), &marker) {
        Ok(()) => Ok(()),
        Err((true, e)) => Err(format!(
            "{ERASE_MARKER_FILE} was written but its folder could not be synced ({e}); the marker is in place, so CashPilot Club will not open {} until the same cleanup runs again and finishes",
            app_dir.display()
        )),
        Err((false, e)) => Err(format!("cannot write {ERASE_MARKER_FILE}: {e}")),
    }
}

/// Whether the `.takeover.lock` this cleanup holds is still the one linked in `app_dir`.
/// If the folder was moved away (another cleanup renamed it to its tombstone) and a new
/// installation now sits at the path, the held lock no longer covers what is there, so
/// nothing may act on it. `None` (no lock) is decided by the callers.
fn installation_lock_still_current(
    app_dir: &Path,
    installation_lock: Option<&HeldFolder>,
) -> Result<(), LockCheck> {
    let Some(lock) = installation_lock else {
        return Ok(());
    };
    match lock_file_still_linked(&lock.takeover.file, &app_dir.join(TAKEOVER_LOCK_FILE)) {
        Ok(true) => Ok(()),
        Ok(false) => Err(LockCheck::Replaced),
        Err(err) => Err(LockCheck::Error(err)),
    }
}

/// Why [`installation_lock_still_current`] failed.
enum LockCheck {
    /// The folder this cleanup locked was moved away, and whatever is at the path now
    /// is not covered by its lock.
    Replaced,
    /// The check itself failed (the lock file could not be read).
    Error(String),
}

/// The note next to `app_dir` that records the installation found in its place. A
/// short name derived from the folder's name as the parent directory stores it, so
/// every spelling that opens the same folder (`CashPilot` and `cashpilot` on a
/// case-insensitive volume) finds one note, and two folders whose names differ only in
/// case on a case-sensitive volume keep two. When nothing is at `app_dir`, the name as
/// given is used.
fn replacement_note_path(app_dir: &Path) -> Option<PathBuf> {
    let parent = app_dir.parent()?;
    let given = app_dir.file_name()?;
    let name = stored_entry_name(parent, given, app_dir).unwrap_or_else(|| given.to_owned());
    let digest = Sha256::digest(name.to_string_lossy().as_bytes());
    let tag: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    Some(parent.join(format!(".cashpilot-cleanup-stopped-{tag}")))
}

/// The name under which `parent` stores the entry that `app_dir` opens, found among
/// the entries whose name matches `given` ignoring case and proven by its file
/// identity. `None` when nothing is at `app_dir` or no entry can be proven.
fn stored_entry_name(
    parent: &Path,
    given: &std::ffi::OsStr,
    app_dir: &Path,
) -> Option<std::ffi::OsString> {
    let target = entry_identity(app_dir).ok()?;
    let wanted = given.to_string_lossy().to_lowercase();
    let mut fallback = None;
    for entry in fs::read_dir(parent).ok()?.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().to_lowercase() != wanted {
            continue;
        }
        if name == given {
            // A name spelled as given that is the same entry wins outright.
            if entry_identity(&entry.path()).ok() == Some(target) {
                return Some(name);
            }
        } else if fallback.is_none() && entry_identity(&entry.path()).ok() == Some(target) {
            fallback = Some(name);
        }
    }
    fallback
}

/// The identity of the entry at `path` itself, never what a symlink points to:
/// `(device, inode)` on Unix, `(volume serial, file index)` on Windows. It opens
/// nothing inside the entry, so a FIFO or a locked file there cannot block it.
fn entry_identity(path: &Path) -> std::io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let handle = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        crate::takeover::file_identity(&handle).map_err(std::io::Error::other)
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::symlink_metadata(path).map(|_| (0, 0))
    }
}

/// What sits at `app_dir`, as far as a later cleanup needs to recognise it: the
/// identity of the folder entry itself. Launching CashPilot there (which creates
/// `.takeover.lock`) does not change it; only removing the folder and putting another
/// one at the path does. `None`: nothing is there. An entry that cannot be identified
/// counts as present.
fn installation_identity(app_dir: &Path) -> Option<String> {
    match entry_identity(app_dir) {
        Ok((dev, ino)) => Some(format!("dir {dev}:{ino}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some("unreadable".to_owned()),
    }
}

/// Record the installation now at `app_dir` (if any) next to it, and say why cleanup
/// stopped. Nothing in that installation is touched.
fn record_replacement(app_dir: &Path) -> String {
    let mut msg = format!(
        "another installation now occupies {}; cleanup stopped and will not retry, and nothing in that installation was changed",
        app_dir.display()
    );
    let (Some(note), Some(identity)) = (
        replacement_note_path(app_dir),
        installation_identity(app_dir),
    ) else {
        return msg;
    };
    match write_private_atomic(&note, identity.as_bytes()) {
        Ok(()) => msg.push_str(&format!(
            ". Cleanup of this folder refuses while that installation is there; to remove it anyway, delete {} first",
            note.display()
        )),
        Err(e) => msg.push_str(&format!(
            ". Could not record it in {} ({e}): do not run this cleanup for {} while that installation is there",
            note.display(),
            app_dir.display()
        )),
    }
    msg
}

/// The refusal for a cleanup of `app_dir` while the installation an earlier cleanup
/// found there is still in place. A note whose installation is gone is removed.
fn replacement_still_present(app_dir: &Path) -> Option<String> {
    let note = replacement_note_path(app_dir)?;
    let recorded = match crate::crypto::read_regular_file_nonblocking(&note) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            return Some(format!(
                "cannot read {} ({e}), which an earlier cleanup left because another installation took the place of {}; cleanup stopped and will not retry",
                note.display(),
                app_dir.display()
            ));
        }
    };
    if installation_identity(app_dir).as_deref() == Some(recorded.as_str()) {
        return Some(format!(
            "an earlier cleanup found another installation at {}, and it is still there; cleanup stopped and will not retry, and nothing was changed. To remove that installation anyway, delete {} first",
            app_dir.display(),
            note.display()
        ));
    }
    let _ = fs::remove_file(&note);
    None
}

/// What cleanup holds on the folder, until the folder is gone.
struct HeldFolder {
    file_keys_only: bool,
    /// Only for `--delete-data`: nobody runs the app on the folder, and nobody can begin.
    #[allow(dead_code)]
    turn: Option<WorkTurn>,
    #[allow(dead_code)]
    helper: Option<HelperLock>,
    takeover: HeldLock,
}

/// Lock `<app_dir>/.takeover.lock` (the takeover's lock) and keep it until the returned
/// handle drops. A missing or non-directory `app_dir` has nothing a takeover could
/// migrate, so it is not locked; the later safety checks still refuse unsafe folders.
fn lock_installation(
    app_dir: &Path,
    wait: std::time::Duration,
) -> Result<Option<HeldFolder>, String> {
    match fs::symlink_metadata(app_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "cannot inspect data folder {}: {e}; nothing was changed",
                app_dir.display()
            ));
        }
    }
    let lock_path = app_dir.join(TAKEOVER_LOCK_FILE);
    let file = crate::crypto::open_regular_lock_file(&lock_path, true)
        .map_err(|e| format!("cannot open {}: {e}", lock_path.display()))?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(format!(
                    "another CashPilot Club process is taking over {}; nothing was changed. Run the cleanup again when it finishes",
                    app_dir.display()
                ));
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(format!("cannot lock {}: {e}", lock_path.display()));
            }
        }
    }
    let lock = HeldFolder {
        file_keys_only: false,
        turn: None,
        helper: None,
        takeover: HeldLock::of(file),
    };
    if !lock_file_still_linked(&lock.takeover.file, &lock_path)? {
        return Err(format!(
            "{} was replaced while cleanup waited for it; nothing was changed",
            lock_path.display()
        ));
    }
    Ok(Some(lock))
}

fn delete_data_folder(
    app_dir: &Path,
    hooks: &dyn UninstallHooks,
    installation_lock: &mut Option<HeldFolder>,
    report: &mut UninstallReport,
) {
    match erase_data_folder(app_dir, hooks, installation_lock) {
        Ok(()) => report
            .lines
            .push(format!("Deleted data folder: {}", app_dir.display())),
        Err(EraseError::InPlace(err)) => report.failures.push(format!(
            "failed to delete data folder {}: {err}; run the cleanup again to finish",
            app_dir.display()
        )),
        Err(EraseError::Replaced) => report.stop_for_replacement(app_dir, "deleted no data"),
        // The data folder path is free again and may already hold a new installation,
        // so the recovery step names the renamed folder, never the original path.
        Err(EraseError::Displaced { path, err }) => {
            report.replaced = true;
            report.failures.push(format!(
                "another installation took the place of {} while cleanup ran and was moved to {} by mistake; moving it back failed ({err}). Nothing was deleted, and cleanup will not retry: move {} back to {}",
                app_dir.display(),
                path.display(),
                path.display(),
                app_dir.display()
            ));
        }
        Err(EraseError::Tombstone { path, err }) => report.failures.push(format!(
            "moved data folder {} to {} for erasing, but could not delete it ({err}); delete {} to finish",
            app_dir.display(),
            path.display(),
            path.display()
        )),
    }
}

/// Why an erase stopped, and where what is left of the old folder sits.
enum EraseError {
    /// Nothing was moved: what is left (with its erase marker) is still at `app_dir`.
    InPlace(String),
    /// Another installation sits at `app_dir` in place of the folder this cleanup
    /// locked (it was put back if the rename had moved it). Nothing was deleted.
    Replaced,
    /// The folder was renamed to the tombstone `path`, which could not be removed.
    /// `app_dir` is free again and may hold a new installation already.
    Tombstone { path: PathBuf, err: String },
    /// A folder that replaced the one this cleanup cleared was renamed to `path` and
    /// could not be moved back. Nothing was deleted; it belongs at `app_dir`.
    Displaced { path: PathBuf, err: String },
}

impl From<String> for EraseError {
    fn from(err: String) -> Self {
        Self::InPlace(err)
    }
}

impl From<LockCheck> for EraseError {
    fn from(lost: LockCheck) -> Self {
        match lost {
            LockCheck::Replaced => Self::Replaced,
            LockCheck::Error(err) => Self::InPlace(err),
        }
    }
}

fn is_windows_directory_symlink(ft: &fs::FileType, path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::{FileTypeExt, MetadataExt};
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        if ft.is_symlink_dir() {
            return true;
        }
        if ft.is_symlink() {
            return fs::symlink_metadata(path)
                .is_ok_and(|m| (m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0);
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = (ft, path);
        false
    }
}

/// Erase a validated data folder so that a retry can always finish, and so that no
/// launch can start in it while it goes:
/// 1. write `.cashpilot-erasing` (a takeover that sees it refuses with `erasing`);
/// 2. check that lock again, after the marker and before each entry, and remove every
///    other entry while `.takeover.lock` is held. A folder that replaced ours loses the
///    marker of this run and stays;
/// 3. rename the folder, with the marker and the lock file still inside, to a sibling
///    tombstone. On Unix the lock is held across the rename. Windows refuses to rename
///    a folder with an open handle inside, so the lock is released just before the
///    single atomic rename; a takeover in between finds the marker and refuses, and a
///    lock it holds makes the rename fail, which leaves the marker in place. Before the
///    marker is written, the held lock must still be the one linked at `app_dir`, so a
///    cleanup whose folder another cleanup already moved away erases nothing;
/// 4. check that the tombstone holds the marker this run wrote. If it does not, the
///    renamed folder is one that replaced ours after the lock was released (Windows)
///    or moved: it is renamed back, nothing is deleted, and cleanup stops with
///    [`EXIT_REPLACED`] instead of asking for a retry;
/// 5. delete only the tombstone.
///
/// The marker and the lock file are never unlinked from `app_dir` itself, so a launch
/// can never take a fresh lock there and start work while the old folder is deleted.
/// After the rename, a failure concerns the tombstone only: `app_dir` is left alone,
/// because a new installation may already be there.
///
/// This protects against processes that respect `.takeover.lock` (takeover, another
/// cleanup). A process that ignores the lock can still swap the folder between one check
/// of step 2 and the removal right after it. The new folder then loses that one entry.
/// Only a lock that the OS enforces against every process would close that window.
fn erase_data_folder(
    app_dir: &Path,
    hooks: &dyn UninstallHooks,
    installation_lock: &mut Option<HeldFolder>,
) -> Result<(), EraseError> {
    match fs::symlink_metadata(app_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(EraseError::InPlace(e.to_string())),
        Ok(_) => {}
    }
    // On an error nothing was renamed. A marker that the erase wrote stays in place
    // (the loop never removes it), so a retry is still authorized. Nothing writes a
    // marker into an unlocked folder that appeared while cleanup ran, or into a folder
    // that replaced the locked one.
    let tombstone = clear_and_rename_to_tombstone(app_dir, hooks, installation_lock)?;
    // Rename, then verify, then delete: what was renamed must still hold this run's
    // marker. Otherwise the folder this cleanup cleared went away (another cleanup
    // erased it; on Windows the lock is released before the rename) and a new
    // installation was renamed in its place. It goes back and nothing is deleted
    // (r15b re-check I11). The same check runs on every OS.
    if !holds_our_erase_marker(&tombstone) {
        return Err(match hooks.rename_dir(&tombstone, app_dir) {
            Ok(()) => EraseError::Replaced,
            Err(err) => EraseError::Displaced {
                path: tombstone,
                err,
            },
        });
    }
    let _ = fs::remove_file(tombstone.join(TAKEOVER_LOCK_FILE));
    if let Err(err) = hooks.remove_dir_all(&tombstone) {
        if fs::symlink_metadata(&tombstone).is_ok() {
            let _ = write_private_atomic(&tombstone.join(ERASE_MARKER_FILE), erase_run_marker());
        }
        return Err(EraseError::Tombstone {
            path: tombstone,
            err,
        });
    }
    Ok(())
}

/// Steps 1-3 of [`erase_data_folder`]. Returns the tombstone path once the folder is
/// renamed; any error means `app_dir` was not renamed.
fn clear_and_rename_to_tombstone(
    app_dir: &Path,
    hooks: &dyn UninstallHooks,
    installation_lock: &mut Option<HeldFolder>,
) -> Result<PathBuf, EraseError> {
    let Some(lock) = installation_lock.take() else {
        // The folder existed when cleanup began only if it was locked then. One that
        // appeared since is another installation: it is not erased.
        return Err(EraseError::Replaced);
    };
    installation_lock_still_current(app_dir, Some(&lock))?;
    clear_and_rename_locked(app_dir, hooks, lock)
}

/// [`clear_and_rename_to_tombstone`] once the lock is checked.
fn clear_and_rename_locked(
    app_dir: &Path,
    hooks: &dyn UninstallHooks,
    lock: HeldFolder,
) -> Result<PathBuf, EraseError> {
    let marked = write_erase_marker(app_dir, hooks, lock.file_keys_only);
    let still_ours = installation_lock_still_current(app_dir, Some(&lock));
    // The marker went into the folder of another installation, which it would block.
    if matches!(still_ours, Err(LockCheck::Replaced)) && holds_our_erase_marker(app_dir) {
        let _ = fs::remove_file(app_dir.join(ERASE_MARKER_FILE));
    }
    still_ours?;
    marked?;
    let entries = fs::read_dir(app_dir).map_err(|e| e.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if name == ERASE_MARKER_FILE
            || name == TAKEOVER_LOCK_FILE
            || LOCK_FILES.iter().any(|lock| name == *lock)
        {
            continue;
        }
        installation_lock_still_current(app_dir, Some(&lock))?;
        let path = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if ft.is_dir() {
            hooks.remove_dir_all(&path)?;
        } else if is_windows_directory_symlink(&ft, &path) {
            fs::remove_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        } else {
            fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    let tombstone = tombstone_path_for(app_dir)
        .ok_or_else(|| "cannot compute a tombstone path to finish the erase".to_owned())?;
    #[cfg(target_os = "windows")]
    {
        drop(lock);
        hooks.rename_dir(app_dir, &tombstone).map_err(|e| {
            format!(
                "could not rename the folder to {} ({e}); the erase marker stays in place",
                tombstone.display()
            )
        })?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let renamed = hooks.rename_dir(app_dir, &tombstone);
        drop(lock);
        renamed.map_err(|e| {
            format!(
                "could not rename the folder to {} ({e}); the erase marker stays in place",
                tombstone.display()
            )
        })?;
    }
    Ok(tombstone)
}

/// A sibling of `app_dir` with a short name that does not depend on the folder's own
/// name, so it fits a 255-byte name limit whatever the folder is called.
fn tombstone_path_for(app_dir: &Path) -> Option<PathBuf> {
    let parent = app_dir.parent()?;
    app_dir.file_name()?;
    let mut rand = [0u8; 8];
    let suffix = if getrandom::fill(&mut rand).is_ok() {
        rand.iter().map(|b| format!("{b:02x}")).collect::<String>()
    } else {
        format!("{}", std::process::id())
    };
    Some(parent.join(format!(
        ".cashpilot-erasing-{}-{suffix}",
        std::process::id()
    )))
}

#[cfg(target_os = "windows")]
fn encode_ps_utf16le(script: &str) -> String {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    STANDARD.encode(bytes)
}

#[cfg(target_os = "windows")]
fn run_powershell(script: &str, envs: &[(&str, &str)]) -> Result<std::process::Output, String> {
    let encoded = encode_ps_utf16le(script);
    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded]);
    cmd.envs(envs.iter().copied());
    crate::helper::run_command_with_timeout(cmd, COMMAND_LIMIT, "powershell.exe")
}

#[cfg(target_os = "windows")]
fn run_powershell_utf8(script: &str, envs: &[(&str, &str)]) -> Result<String, String> {
    let out = run_powershell(script, envs)?;
    if !out.status.success() {
        return Err(format!(
            "powershell.exe exited with status {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "windows")]
fn run_powershell_status(script: &str, envs: &[(&str, &str)]) -> Result<bool, String> {
    Ok(run_powershell(script, envs)?.status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One process, as the system shows it, and the clock of a Linux computer.
    struct OneProcess {
        exe: Option<&'static str>,
        time: i64,
        mark: Option<StartMark>,
        moves: bool,
        /// The clock is set right before the stop, which then ends nothing.
        set_again: bool,
        stopped: std::cell::RefCell<Vec<i64>>,
    }

    impl UninstallHooks for OneProcess {
        fn disarm_run_once(&self) -> Result<(), String> {
            Ok(())
        }
        fn remove_containers(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn process_identity(&self, pid: i32) -> ProcessProbe {
            assert!(pid > 0, "no process has this number");
            match self.exe {
                _ if !self.stopped.borrow().is_empty() && !self.set_again => ProcessProbe::NotFound,
                Some(exe) => ProcessProbe::Alive(ProcessIdentity {
                    exe_path: exe.to_owned(),
                    create_time_ms: self.time,
                }),
                None => ProcessProbe::Unreadable {
                    create_time_ms: Some(self.time),
                    reason: "denied".to_owned(),
                },
            }
        }
        fn process_alive(&self, _: i32) -> bool {
            true
        }
        fn start_mark(&self, _: i32) -> Option<StartMark> {
            self.mark.clone()
        }
        fn start_time_may_move(&self, _: i32, read: bool) -> bool {
            self.moves || read
        }
        fn stop_native_process(&self, _: &str, _: i32) -> Result<(), String> {
            unreachable!("only the checked stop")
        }
        fn stop_verified_native_process(
            &self,
            _: &str,
            _: i32,
            _: &str,
            time: i64,
        ) -> Result<(), String> {
            self.stopped.borrow_mut().push(time);
            Ok(())
        }
        fn remove_native_firewall(&self, _: &str, _: &str) -> Result<FirewallRemoval, String> {
            Ok(FirewallRemoval::Removed(String::new()))
        }
    }

    const NOTED_TIME: i64 = 1_700_000_000_000;
    const MOVED_TIME: i64 = NOTED_TIME + 3_600_000;

    fn mark(boot_id: &str, start_ticks: i64) -> Option<StartMark> {
        let boot_id = boot_id.to_owned();
        Some(StartMark {
            boot_id,
            start_ticks,
        })
    }

    fn noted(with_mark: bool) -> NativeRegistryEntry {
        let mut entry = serde_json::json!({
            "slug": "demo", "pid": 42, "exePath": "/x/demo", "createTime": NOTED_TIME,
        });
        if with_mark {
            entry["bootId"] = "boot-a".into();
            entry["startTicks"] = 700.into();
        }
        serde_json::from_value(entry).unwrap()
    }

    /// On Linux the start time of a process moves with the clock. The process still runs, so its
    /// files must not go. The marks tell it for sure; without them it is not known.
    #[test]
    fn a_moved_clock_never_makes_a_running_service_look_gone() {
        let ask = |with_mark, exe, time, mark| {
            let hooks = OneProcess {
                exe,
                time,
                mark,
                moves: true,
                set_again: false,
                stopped: Default::default(),
            };
            match check_entry_ownership(&noted(with_mark), &hooks) {
                EntryOwnership::Ours => "ours",
                EntryOwnership::NotOurs => "gone",
                EntryOwnership::Unknown(_) => "unknown",
            }
        };
        let (demo, now) = (Some("/x/demo"), mark("boot-a", 700));
        assert_eq!(ask(true, demo, MOVED_TIME, now.clone()), "ours");
        assert_eq!(ask(true, demo, NOTED_TIME, now.clone()), "ours");
        assert_eq!(ask(true, None, MOVED_TIME, now.clone()), "unknown");
        // Another process has the number now, whatever the clock says.
        for other in [mark("boot-b", 700), mark("boot-a", 701)] {
            assert_eq!(ask(true, demo, NOTED_TIME, other.clone()), "gone");
            assert_eq!(ask(true, None, NOTED_TIME, other), "gone");
        }
        // An entry of an earlier version has no mark, or the mark cannot be read now.
        assert_eq!(ask(false, demo, NOTED_TIME, now.clone()), "ours");
        assert_eq!(ask(false, demo, MOVED_TIME, now.clone()), "unknown");
        assert_eq!(ask(false, None, MOVED_TIME, now.clone()), "unknown");
        assert_eq!(ask(true, demo, MOVED_TIME, None), "unknown");
        assert_eq!(ask(false, Some("/x/other"), MOVED_TIME, now), "gone");
    }

    /// Somebody else, such as root, runs the uninstall. The program that it can read is the noted
    /// one, so the service may still run. A program that it cannot read is of another account.
    #[test]
    fn a_moved_clock_counts_for_the_service_of_another_account_too() {
        for (exe, gone) in [
            (Some("/x/demo"), false),
            (Some("/x/other"), true),
            (None, true),
        ] {
            let hooks = OneProcess {
                exe,
                time: MOVED_TIME,
                mark: None,
                moves: false,
                set_again: false,
                stopped: Default::default(),
            };
            let answer = check_entry_ownership(&noted(false), &hooks);
            assert_eq!(
                answer == EntryOwnership::NotOurs,
                gone,
                "{exe:?}: {answer:?}"
            );
        }
    }

    /// The clock is set between the look and the stop. The stop then takes the process for another
    /// one and leaves it, so its files stay.
    #[test]
    fn a_clock_set_right_before_the_stop_keeps_the_files() {
        for with_mark in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let files = dir.path().join("native/demo");
            fs::create_dir_all(&files).unwrap();
            let list = serde_json::json!({ "entries": { "demo": noted(with_mark) } });
            fs::write(dir.path().join("native/state.json"), list.to_string()).unwrap();
            let hooks = OneProcess {
                exe: Some("/x/demo"),
                time: NOTED_TIME,
                mark: mark("boot-a", 700),
                moves: true,
                set_again: true,
                stopped: Default::default(),
            };
            assert!(remove_native_earners_with_hooks(dir.path(), &hooks).is_err());
            assert_eq!(hooks.stopped.borrow().len(), 1);
            assert!(files.exists());
        }
    }

    /// The uninstall ends that service first, by the start time that the system shows now, and only
    /// then its files go. What is not known keeps the files.
    #[test]
    fn a_moved_clock_never_takes_the_files_of_a_running_service() {
        for with_mark in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let files = dir.path().join("native/demo");
            fs::create_dir_all(&files).unwrap();
            let list = serde_json::json!({ "entries": { "demo": noted(with_mark) } });
            fs::write(dir.path().join("native/state.json"), list.to_string()).unwrap();
            let hooks = OneProcess {
                exe: Some("/x/demo"),
                time: MOVED_TIME,
                mark: mark("boot-a", 700),
                moves: true,
                set_again: false,
                stopped: Default::default(),
            };
            let removed = remove_native_earners_with_hooks(dir.path(), &hooks);
            assert_eq!(removed.is_ok(), with_mark, "{:?}", removed.err());
            assert_eq!(files.exists(), !with_mark);
            let stops: &[i64] = if with_mark { &[MOVED_TIME] } else { &[] };
            assert_eq!(*hooks.stopped.borrow(), stops);
        }
    }

    /// The app ended in the middle of a start. The service may run although no number is noted, or
    /// under another one, so its files stay.
    #[test]
    fn a_start_that_was_not_confirmed_keeps_the_files() {
        for (pid, starting, goes) in [
            (0, serde_json::json!(true), false),
            (42, serde_json::json!(true), false),
            (0, serde_json::json!("2026"), false),
            (0, serde_json::json!(false), true),
            (0, serde_json::Value::Null, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let files = dir.path().join("native/demo");
            fs::create_dir_all(&files).unwrap();
            let mut entry = serde_json::to_value(noted(true)).unwrap();
            entry["pid"] = pid.into();
            entry["starting"] = starting.clone();
            let list = serde_json::json!({ "entries": { "demo": entry } });
            fs::write(dir.path().join("native/state.json"), list.to_string()).unwrap();
            let hooks = OneProcess {
                exe: Some("/x/other"),
                time: NOTED_TIME,
                mark: mark("boot-b", 1),
                moves: true,
                set_again: false,
                stopped: Default::default(),
            };
            let removed = remove_native_earners_with_hooks(dir.path(), &hooks);
            assert_eq!(
                removed.is_ok(),
                goes,
                "{pid} {starting}: {:?}",
                removed.err()
            );
            assert_eq!(files.exists(), !goes, "{pid} {starting}");
        }
    }

    /// The real answer of this system.
    #[test]
    fn the_mark_of_a_process_is_known_on_linux_and_stays() {
        let pid = i32::try_from(std::process::id()).unwrap();
        let now = StartMark::of_process(pid);
        assert_eq!(now.is_some(), cfg!(target_os = "linux"));
        assert_eq!(now, StartMark::of_process(pid));
        for read in [true, false] {
            assert_eq!(start_time_may_move(pid, read), cfg!(target_os = "linux"));
        }
    }

    /// A command (`Verb-Noun`) makes PowerShell look for its module first.
    #[test]
    fn the_firewall_rule_is_looked_up_without_a_powershell_command() {
        let command = FIREWALL_RULE_LOOKUP
            .split(|c: char| !c.is_alphanumeric() && c != '-')
            .find(|word| word.trim_matches('-').contains('-'));
        assert_eq!(command, None);
    }

    #[test]
    fn a_windows_path_is_compared_as_windows_reads_it() {
        let same = r"c:/programdata/cashpilot";
        for (path, text) in [
            (r"C:\ProgramData\CashPilot", same),
            (r"C:\\ProgramData\.\CashPilot\", same),
            (r"C:/ProgramData/CashPilot", same),
            (r"C:\ProgramData\CashPilot.", same),
            (r"C:\ProgramData\CashPilot . ", same),
            (r"C:\ProgramData.\CashPilot\ ", same),
            (r"\\?\C:\ProgramData\CashPilot", same),
            (r"\\.\c:\ProgramData\CashPilot", same),
            (r"\\.\\C:\ProgramData\CashPilot", same),
            (r"\??\C:\ProgramData\CashPilot", same),
            (r"\\?\UNC\Host\Share\New.", "/host/share/new"),
            (r"\\Host\Share\New", "/host/share/new"),
            (r"C:\a\..\b", "c:/a/../b"),
            (r"C:\a.b\ c", "c:/a.b/ c"),
            (r"C:\", "c:"),
        ] {
            assert_eq!(comparable_path(Path::new(path)), text, "{path}");
        }
        // On the other systems a dot or a space at the end belongs to the name.
        #[cfg(not(windows))]
        for (path, text) in [
            ("/Users/Me/New.", "/Users/Me/New."),
            ("/Users/Me./New ", "/Users/Me./New "),
            ("/Users/Me/...//New/", "/Users/Me/.../New"),
            ("//?/C:/New", "/?/C:/New"),
            ("/", "/"),
        ] {
            assert_eq!(comparable_path(Path::new(path)), text, "{path}");
        }
    }

    /// In doubt nothing is deleted.
    #[test]
    fn no_other_way_to_write_the_folder_of_a_secure_vm_is_deleted() {
        for path in crate::handover::folder::SECURE_VM_PATHS {
            check_not_containing_protected_vm_dir(Path::new(path), None).expect_err(path);
        }
        for path in crate::handover::folder::OTHER_PATHS {
            assert_eq!(
                check_not_containing_protected_vm_dir(Path::new(path), None),
                Ok(()),
                "{path}"
            );
        }
    }

    /// CodeRabbit #1434 uninstall.rs:1413: an erase that refuses an unlocked folder (one
    /// that appeared while cleanup ran) writes no erase marker into it.
    #[test]
    fn r15_refused_unlocked_erase_writes_no_marker() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("config.json"), b"{}").unwrap();
        let res = erase_data_folder(&app, &LiveUninstallHooks, &mut None);
        assert!(matches!(res, Err(EraseError::Replaced)));
        assert!(!app.join(ERASE_MARKER_FILE).exists());
        assert!(app.join("config.json").exists());
    }

    /// CodeRabbit #1434 uninstall.rs:1472: a cleanup whose locked folder was moved away
    /// (another cleanup renamed it to a tombstone) and replaced by a new installation
    /// erases nothing at the path: the lock it holds is not the new folder's. Unix only:
    /// Windows refuses to rename a folder while the lock handle inside it is open, so
    /// the move cannot be staged there.
    #[cfg(unix)]
    #[test]
    fn r15_stale_installation_lock_erases_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("CashPilot");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("config.json"), b"{}").unwrap();
        let mut lock = lock_installation(&app, std::time::Duration::from_secs(1)).unwrap();
        assert!(lock.is_some());
        fs::rename(&app, tmp.path().join(".moved")).unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("config.json"), b"{\"new\":true}").unwrap();

        let res = erase_data_folder(&app, &LiveUninstallHooks, &mut lock);
        assert!(matches!(res, Err(EraseError::Replaced)));
        assert_eq!(
            fs::read(app.join("config.json")).unwrap(),
            b"{\"new\":true}"
        );
        assert!(!app.join(ERASE_MARKER_FILE).exists());
    }

    /// Docker lists a container and then never comes back. The cleanup says so and goes on.
    #[cfg(unix)]
    #[test]
    fn a_docker_that_hangs_is_given_up() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let docker = tmp.path().join("docker");
        for (script, step) in [
            ("exec sleep 60", "docker ps"),
            (r#"[ "$1" = ps ] && echo abc || exec sleep 60"#, "docker rm"),
        ] {
            fs::write(&docker, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
            let start = std::time::Instant::now();
            let limit = std::time::Duration::from_secs(2);
            let err = remove_containers_with(docker.as_os_str(), limit).unwrap_err();
            assert!(err.contains(&format!("{step} timed out")), "{err}");
            assert!(err.contains(MANUAL_DOCKER_REMOVE_CMD), "{err}");
            assert!(start.elapsed().as_secs() < 30);
        }
        fs::write(
            &docker,
            "#!/bin/sh\n[ $1 = ps ] && printf 'a\\nb\\n'\nexit 0\n",
        )
        .unwrap();
        let limit = std::time::Duration::from_secs(30);
        let gone = remove_containers_with(docker.as_os_str(), limit).unwrap();
        assert_eq!(gone, ["a", "b"]);
    }

    /// The second handle stands for the copy a child process has for a moment.
    #[test]
    fn a_finished_cleanup_frees_the_folder_while_a_copy_of_its_handle_is_open() {
        let tmp = tempfile::tempdir().unwrap();
        let lock = || lock_installation(tmp.path(), std::time::Duration::ZERO);
        let held = lock().unwrap().unwrap();
        let copy = held.takeover.file.try_clone().unwrap();
        assert!(lock().is_err());
        drop(held);
        assert!(lock().unwrap().is_some());
        drop(copy);
    }

    /// CodeRabbit #1434 uninstall.rs:1503: the tombstone name does not grow with the
    /// folder's name, so a folder with a 255-byte name still gets a valid sibling name.
    #[test]
    fn r15_tombstone_name_is_short_whatever_the_folder_name() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("a".repeat(255));
        let tomb = tombstone_path_for(&app).unwrap();
        assert_eq!(tomb.parent(), app.parent());
        let name = tomb.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.len() < 64, "{name}");
        assert!(name.starts_with(".cashpilot-erasing-"), "{name}");
        assert_ne!(tombstone_path_for(&app), Some(tomb), "each name is unique");
    }
}
