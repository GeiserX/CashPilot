//! `--uninstall-cleanup [--remove-earners] [--delete-data] [--data-dir <path>]`
//! (§7 #26, M6, Minor 1, Minor 2, matrix rows 26 & 31).
//!
//! Mirrors Go `uninstall.go`:
//! - Always stops & removes the background helper and disarms the Windows RunOnce entry.
//! - Removes earner containers only with `--remove-earners` (reporting unreachable Docker as
//!   an error with the manual cleanup command, M6).
//! - Verifies `entry_is_ours` (exe path + process creation time) before signalling any
//!   native earner PID, removes its Windows Firewall rule using Go's exact display name
//!   `CashPilot: block {slug} from private networks ({sha8})`, notes any expected rule that
//!   `netsh` reports as missing, and THEN deletes the native folders (M6).
//! - Validates `safe_data_dir_for_delete` BEFORE deleting keychain secrets or the folder (Minor 1 & 2).
//! - Never removes the Secure VM data folder.

use crate::crypto::{NativeRegistryEntry, load_native_registry};
use crate::helper::HelperManager;
use crate::keychain::{KeychainBackend, delete_all_keychain_secrets};
use crate::paths::safe_data_dir_for_delete;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub const MANUAL_DOCKER_REMOVE_CMD: &str =
    "docker rm -f $(docker ps -aq --filter label=cashpilot.runtime=existing-docker)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallOptions {
    pub remove_earners: bool,
    pub delete_data: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallReport {
    pub exit_code: u8,
    pub lines: Vec<String>,
    pub failures: Vec<String>,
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
    /// Process identity could not be read (permission denied, OS error, parse error).
    Unreadable(String),
}

/// Ownership verdict for a native earner entry in `native/state.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryOwnership {
    Ours,
    NotOurs,
    Unknown(String),
}

/// Outcome of removing an expected Windows Firewall rule for a native earner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirewallRemoval {
    Removed(String),
    NotFound(String),
}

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

/// Compute Go's exact Windows Firewall rule display name (`internal/runtime/firewall.go:34-37`):
/// `CashPilot: block {slug} from private networks ({sha8})`
/// where `sha8` is the first 4 bytes (8 lowercase hex chars) of `SHA-256(lowercase(clean(program)))`.
pub fn firewall_rule_name(slug: &str, program: &str) -> String {
    let cleaned = clean_program_path(program).to_lowercase();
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
    let rest = if is_win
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
    fn stop_native_process(&self, slug: &str, pid: i32) -> Result<(), String>;
    fn remove_native_firewall(&self, slug: &str, bin_path: &str)
    -> Result<FirewallRemoval, String>;
    fn remove_dir_all(&self, dir: &Path) -> Result<(), String> {
        if dir.exists() {
            fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn secure_vm_dir(&self) -> Option<PathBuf> {
        None
    }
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

/// Go's `entryIsOurs` check (`internal/runtime/native.go:713-723`) with fail-closed
/// "can't tell -> refuse" semantics:
/// - `pid <= 0` -> `NotOurs`.
/// - Neither `exePath` nor `createTime` recorded (legacy registry) -> `Ours` if alive, else `NotOurs`.
/// - `ProcessProbe::Alive(live)` -> `Ours` iff BOTH `exe_path == entry.exe_path` AND `create_time_ms == entry.create_time`.
/// - `ProcessProbe::NotFound` -> `NotOurs` (already exited).
/// - `ProcessProbe::Unreadable(reason)` -> `Unknown(reason)` (uninstall MUST fail and keep folder + `state.json`).
pub fn check_entry_ownership(entry: &NativeRegistryEntry, hooks: &dyn UninstallHooks) -> EntryOwnership {
    if entry.pid <= 0 {
        return EntryOwnership::NotOurs;
    }
    if entry.exe_path.is_empty() && entry.create_time == 0 {
        return if hooks.process_alive(entry.pid) {
            EntryOwnership::Ours
        } else {
            EntryOwnership::NotOurs
        };
    }
    match hooks.process_identity(entry.pid) {
        ProcessProbe::Alive(live) => {
            if live.exe_path == entry.exe_path && live.create_time_ms == entry.create_time {
                EntryOwnership::Ours
            } else {
                EntryOwnership::NotOurs
            }
        }
        ProcessProbe::NotFound => EntryOwnership::NotOurs,
        ProcessProbe::Unreadable(reason) => EntryOwnership::Unknown(reason),
    }
}

pub fn entry_is_ours(entry: &NativeRegistryEntry, hooks: &dyn UninstallHooks) -> bool {
    matches!(check_entry_ownership(entry, hooks), EntryOwnership::Ours)
}

/// Default live hooks for `--uninstall-cleanup`.
pub struct LiveUninstallHooks;

impl UninstallHooks for LiveUninstallHooks {
    fn disarm_run_once(&self) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            let out = std::process::Command::new("reg")
                .args([
                    "delete",
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\RunOnce",
                    "/v",
                    "!CashPilotResumeSetup",
                    "/f",
                ])
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                if !stderr.contains("unable to find") && !stderr.contains("not found") {
                    return Err(stderr.trim().to_owned());
                }
            }
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(())
        }
    }

    fn remove_containers(&self) -> Result<Vec<String>, String> {
        let list = std::process::Command::new("docker")
            .args([
                "ps",
                "-aq",
                "--filter",
                "label=cashpilot.runtime=existing-docker",
            ])
            .output()
            .map_err(|e| {
                format!(
                    "Docker is unreachable ({e}); remove containers manually with: {MANUAL_DOCKER_REMOVE_CMD}"
                )
            })?;
        if !list.status.success() {
            let stderr = String::from_utf8_lossy(&list.stderr).trim().to_owned();
            return Err(format!(
                "Docker is unreachable ({stderr}); remove containers manually with: {MANUAL_DOCKER_REMOVE_CMD}"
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
        let mut cmd = std::process::Command::new("docker");
        cmd.args(["rm", "-f"]);
        for id in &ids {
            cmd.arg(id);
        }
        let out = cmd.output().map_err(|e| {
            format!(
                "failed to remove Docker containers ({e}); run manually: {MANUAL_DOCKER_REMOVE_CMD}"
            )
        })?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(format!(
                "failed to remove Docker containers ({stderr}); run manually: {MANUAL_DOCKER_REMOVE_CMD}"
            ));
        }
        Ok(ids)
    }

    fn process_identity(&self, pid: i32) -> ProcessProbe {
        if pid <= 0 {
            return ProcessProbe::NotFound;
        }
        #[cfg(target_os = "macos")]
        {
            macos_process_identity(pid)
        }
        #[cfg(target_os = "linux")]
        {
            linux_process_identity(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows_process_identity(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            ProcessProbe::Unreadable("unsupported OS for live process identity probe".to_owned())
        }
    }

    fn process_alive(&self, pid: i32) -> bool {
        if pid <= 0 {
            return false;
        }
        #[cfg(unix)]
        #[allow(unsafe_code)]
        {
            let rc = unsafe { libc::kill(pid, 0) };
            if rc == 0 {
                return true;
            }
            // EPERM means the process exists even though we cannot signal it.
            std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
        #[cfg(windows)]
        {
            windows_process_alive(pid)
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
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
                if err.raw_os_error() != Some(libc::ESRCH) {
                    return Err(format!("failed to stop pid {pid}: {err}"));
                }
            }
            Ok(())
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

    fn remove_native_firewall(
        &self,
        slug: &str,
        bin_path: &str,
    ) -> Result<FirewallRemoval, String> {
        let rule_name = firewall_rule_name(slug, bin_path);
        #[cfg(windows)]
        {
            windows_remove_firewall_via(
                &rule_name,
                |name| {
                    let ps_lit = format!("'{}'", name.replace('\'', "''"));
                    let script = format!(
                        "$ErrorActionPreference = 'Stop'\n\
                         $ProgressPreference = 'SilentlyContinue'\n\
                         [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false\n\
                         $fw = New-Object -ComObject HNetCfg.FwPolicy2\n\
                         $r = $null\n\
                         try {{ $r = $fw.Rules.Item({ps_lit}) }} catch {{ }}\n\
                         @{{ found = ($null -ne $r) }} | ConvertTo-Json -Compress\n"
                    );
                    run_powershell_utf8(&script)
                },
                |name| {
                    let ps_lit = format!("'{}'", name.replace('\'', "''"));
                    let script = format!(
                        "$ErrorActionPreference = 'Stop'\n\
                         $ProgressPreference = 'SilentlyContinue'\n\
                         Get-NetFirewallRule -DisplayName {ps_lit} -ErrorAction Stop | Remove-NetFirewallRule -ErrorAction Stop\n"
                    );
                    run_powershell_status(&script)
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
/// `notes`), and THEN remove its folder and `state.json` (M6).
pub fn remove_native_earners_with_hooks(
    app_dir: &Path,
    hooks: &dyn UninstallHooks,
) -> Result<NativeRemovalSummary, String> {
    let native_dir = app_dir.join("native");
    if !native_dir.exists() {
        return Ok(NativeRemovalSummary {
            removed: Vec::new(),
            notes: Vec::new(),
        });
    }
    let mut removed = Vec::new();
    let mut notes = Vec::new();
    let mut errors = Vec::new();

    let reg = load_native_registry(app_dir)?.unwrap_or_default();
    for (slug, entry) in &reg.entries {
        if entry.pid > 0 {
            match check_entry_ownership(entry, hooks) {
                EntryOwnership::Ours => {
                    if let Err(e) = hooks.stop_native_process(slug, entry.pid) {
                        errors.push(format!("{slug} (stop): {e}"));
                        continue;
                    }
                }
                EntryOwnership::NotOurs => {
                    notes.push(format!(
                        "Skipped PID {} for native earner {slug} (process exited or identity did not match).",
                        entry.pid
                    ));
                }
                EntryOwnership::Unknown(reason) => {
                    errors.push(format!(
                        "{slug} (pid {}): cannot verify process identity ({reason}); keeping earner folder and state.json",
                        entry.pid
                    ));
                    continue;
                }
            }
        }
        if !entry.firewall_block.is_empty() {
            match hooks.remove_native_firewall(slug, &entry.bin_path) {
                Ok(FirewallRemoval::Removed(_)) => {}
                Ok(FirewallRemoval::NotFound(rule)) => {
                    notes.push(format!(
                        "Expected firewall rule was not found (no rules matched): {rule}"
                    ));
                }
                Err(e) => {
                    errors.push(format!("{slug} (firewall): {e}"));
                    continue;
                }
            }
        }
        let slug_dir = native_dir.join(slug);
        if slug_dir.exists()
            && let Err(e) = hooks.remove_dir_all(&slug_dir)
        {
            errors.push(format!("{slug} (delete): {e}"));
            continue;
        }
        removed.push(slug.clone());
    }

    if errors.is_empty() {
        let state_path = native_dir.join("state.json");
        if state_path.exists() {
            let _ = fs::remove_file(&state_path);
        }
        Ok(NativeRemovalSummary { removed, notes })
    } else {
        Err(errors.join("; "))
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

    // 1. Stop and uninstall background helper.
    let _ = helper.stop();
    match helper.status() {
        Err(err) => report
            .failures
            .push(format!("helper status check failed: {err}")),
        Ok(st) if !st.installed => {
            report
                .lines
                .push("No background helper was registered.".to_owned());
        }
        Ok(st) => match helper.uninstall() {
            Ok(()) => report
                .lines
                .push(format!("Removed background helper ({}).", st.label)),
            Err(err) => report.failures.push(format!(
                "failed to remove background helper ({}): {err}",
                st.label
            )),
        },
    }

    // 2. Disarm RunOnce value.
    match hooks.disarm_run_once() {
        Ok(()) => report
            .lines
            .push("Removed setup resume entry (!CashPilotResumeSetup).".to_owned()),
        Err(err) => report
            .failures
            .push(format!("failed to remove RunOnce entry: {err}")),
    }

    // 3. Optionally remove Docker earners.
    if opts.remove_earners {
        match hooks.remove_containers() {
            Ok(names) if names.is_empty() => {
                report
                    .lines
                    .push("No CashPilot earner containers found.".to_owned());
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
    } else {
        report
            .lines
            .push("Kept earner containers (--remove-earners not set).".to_owned());
    }

    // 4. Stop verified native earners, remove their firewall rules, then remove their folders (M6).
    if opts.remove_earners || opts.delete_data {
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
            Err(err) => report
                .failures
                .push(format!("failed to remove native earners: {err}")),
        }
    }

    // 5. Optionally delete keychain secrets and the resolved app folder.
    //    Minor 1 & 2: validate `safe_data_dir_for_delete` BEFORE deleting keychain secrets!
    if opts.delete_data {
        let home = hooks.user_home();
        match safe_data_dir_for_delete(app_dir, home.as_deref()) {
            Err(err) => report
                .failures
                .push(format!("refused to delete unsafe data folder: {err}")),
            Ok(()) => {
                match delete_all_keychain_secrets(keychain) {
                    Ok(()) => report
                        .lines
                        .push("Removed saved keychain entries.".to_owned()),
                    Err(err) => report
                        .failures
                        .push(format!("failed to remove keychain entries: {err}")),
                }
                match hooks.remove_dir_all(app_dir) {
                    Ok(()) => report
                        .lines
                        .push(format!("Deleted data folder: {}", app_dir.display())),
                    Err(err) => report.failures.push(format!(
                        "failed to delete data folder {}: {err}",
                        app_dir.display()
                    )),
                }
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

    report.exit_code = if report.failures.is_empty() { 0 } else { 1 };
    report
}

// ---------------------------------------------------------------------------
// Live OS process identity probes (matching gopsutil exePath + createTime ms)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_process_identity(pid: i32) -> ProcessProbe {
    // Verify whether the PID exists first so ESRCH is cleanly NotFound.
    if unsafe { libc::kill(pid, 0) } != 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        return ProcessProbe::NotFound;
    }

    let mut path_buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let path_len = unsafe {
        libc::proc_pidpath(
            pid,
            path_buf.as_mut_ptr().cast::<libc::c_void>(),
            path_buf.len() as u32,
        )
    };
    if path_len <= 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return ProcessProbe::NotFound;
        }
        return ProcessProbe::Unreadable(format!("proc_pidpath(pid={pid}) failed: {err}"));
    }
    let exe_path = String::from_utf8_lossy(&path_buf[..path_len as usize]).into_owned();

    let mut bsd: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let bsd_size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let info_len = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut bsd as *mut libc::proc_bsdinfo).cast::<libc::c_void>(),
            bsd_size,
        )
    };
    if info_len <= 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return ProcessProbe::NotFound;
        }
        return ProcessProbe::Unreadable(format!("proc_pidinfo(pid={pid}) failed: {err}"));
    }

    // Matches gopsutil darwin CreateTimeWithContext:
    // int64(bsd.StartTvsec)*1000 + int64(bsd.StartTvusec)/1000
    let create_time_ms =
        (bsd.pbi_start_tvsec as i64) * 1_000 + (bsd.pbi_start_tvusec as i64) / 1_000;
    ProcessProbe::Alive(ProcessIdentity {
        exe_path,
        create_time_ms,
    })
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_process_identity(pid: i32) -> ProcessProbe {
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        return ProcessProbe::NotFound;
    }

    let raw_exe = match fs::read_link(proc_dir.join("exe")) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound && !proc_dir.exists() {
                return ProcessProbe::NotFound;
            }
            return ProcessProbe::Unreadable(format!("readlink /proc/{pid}/exe failed: {e}"));
        }
    };
    let exe_path = raw_exe
        .strip_suffix(" (deleted)")
        .unwrap_or(&raw_exe)
        .to_owned();

    let stat = match fs::read_to_string(proc_dir.join("stat")) {
        Ok(s) => s,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound && !proc_dir.exists() {
                return ProcessProbe::NotFound;
            }
            return ProcessProbe::Unreadable(format!("read /proc/{pid}/stat failed: {e}"));
        }
    };
    let Some(after_comm) = stat.rsplit_once(')').map(|(_, r)| r) else {
        return ProcessProbe::Unreadable(format!("malformed /proc/{pid}/stat"));
    };
    // Field 22 (1-based) is starttime in clock ticks since boot (index 19 after `)`).
    let Some(start_ticks) = after_comm
        .split_whitespace()
        .nth(19)
        .and_then(|s| s.parse::<i64>().ok())
    else {
        return ProcessProbe::Unreadable(format!("missing starttime in /proc/{pid}/stat"));
    };

    let proc_stat = match fs::read_to_string("/proc/stat") {
        Ok(s) => s,
        Err(e) => return ProcessProbe::Unreadable(format!("read /proc/stat failed: {e}")),
    };
    let Some(btime_sec) = proc_stat.lines().find_map(|line| {
        line.strip_prefix("btime ")
            .and_then(|rest| rest.trim().parse::<i64>().ok())
    }) else {
        return ProcessProbe::Unreadable("missing btime in /proc/stat".to_owned());
    };

    let clk_tck = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if clk_tck <= 0 {
        return ProcessProbe::Unreadable("invalid _SC_CLK_TCK".to_owned());
    }
    // Matches gopsutil linux CreateTimeWithContext:
    // (btime + starttime/clk_tck) * 1000
    let create_time_ms = btime_sec * 1_000 + (start_ticks * 1_000) / clk_tck;
    ProcessProbe::Alive(ProcessIdentity {
        exe_path,
        create_time_ms,
    })
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_process_identity(pid: i32) -> ProcessProbe {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, GetLastError,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };

    const WINDOWS_EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        let err = unsafe { GetLastError() };
        if err == ERROR_INVALID_PARAMETER {
            return ProcessProbe::NotFound;
        }
        return ProcessProbe::Unreadable(format!(
            "OpenProcess(pid={pid}) failed with Win32 error {err}"
        ));
    }

    let mut buf = vec![0u16; 4096];
    let mut len = buf.len() as u32;
    let got_name = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    let name_err = if got_name == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };

    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let got_times =
        unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    let times_err = if got_times == 0 {
        unsafe { GetLastError() }
    } else {
        0
    };
    unsafe {
        CloseHandle(handle);
    }

    if got_name == 0 {
        return ProcessProbe::Unreadable(format!(
            "QueryFullProcessImageNameW(pid={pid}) failed with Win32 error {name_err}"
        ));
    }
    if got_times == 0 {
        return ProcessProbe::Unreadable(format!(
            "GetProcessTimes(pid={pid}) failed with Win32 error {times_err}"
        ));
    }
    let exe_path = String::from_utf16_lossy(&buf[..len as usize]);
    let filetime_100ns =
        (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    // Matches gopsutil windows CreateTimeWithContext: Unix epoch ms.
    let create_time_ms =
        (filetime_100ns.saturating_sub(WINDOWS_EPOCH_DIFF_100NS) / 10_000) as i64;
    ProcessProbe::Alive(ProcessIdentity {
        exe_path,
        create_time_ms,
    })
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_process_alive(pid: i32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        return false;
    }
    let mut code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
    unsafe {
        CloseHandle(handle);
    }
    ok != 0 && code == STILL_ACTIVE as u32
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
fn run_powershell_utf8(script: &str) -> Result<String, String> {
    let encoded = encode_ps_utf16le(script);
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .output()
        .map_err(|e| format!("failed to launch powershell.exe: {e}"))?;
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
fn run_powershell_status(script: &str) -> Result<bool, String> {
    let encoded = encode_ps_utf16le(script);
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .output()
        .map_err(|e| format!("failed to launch powershell.exe: {e}"))?;
    Ok(out.status.success())
}
